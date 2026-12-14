//! Fyre GPUI native desktop showcase binary (`fyre-gpui`).
//!
//! Supports:
//! - Default GPU-accelerated GPUI desktop window (`Application::new().with_assets(...)`)
//!   with native macOS Menu Bar, Window Titlebar, keyboard shortcuts, and quit-on-close
//! - `--route /path` or `--route=/path` (16 canonical showcase routes)
//! - `--inspector` (starts with the 3-tab syntax-highlighted Source Inspector open)
//! - `--check` (headless 16-route verification sweep)
//! - `--bench` (Release microbenchmarks for modifier parsing, LRU hits, atomic commits, and 2,000-depth wire round-trip)

use std::collections::BTreeMap;
use std::process::ExitCode;
use std::time::Instant;

use fyre_bridge::wire::{
    WireControlState, WireNodeKind, WireReader, WireSubtreeNode, WireWriter,
};
use fyre_bridge::{FyreNodeId, FyreNodeKind, FyreSubtreeNode};
use fyre_gpui::{FyreCopy, FyreCut, FyrePaste, FyreSelectAll, GpuiModifierParser};
use fyre_showcase_kit::{
    CloseWindow, GoBack, GoForward, Quit, ReloadRoute, ShowcaseController, ShowcaseView,
    ToggleColorScheme, ToggleInspector, find_route, showcase_asset_source,
};
use gpui::{
    AppContext, Application, Bounds, KeyBinding, Menu, MenuItem, OsAction, SystemMenuType,
    TitlebarOptions, WindowBounds, WindowOptions, px, size,
};

struct CliArgs {
    route: String,
    inspector: bool,
    check: bool,
    bench: bool,
    help: bool,
}

fn parse_cli_args() -> CliArgs {
    let mut args = CliArgs {
        route: "/counter".to_owned(),
        inspector: false,
        check: false,
        bench: false,
        help: false,
    };
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0usize;
    while i < raw.len() {
        match raw[i].as_str() {
            "--help" | "-h" => args.help = true,
            "--inspector" => args.inspector = true,
            "--check" => args.check = true,
            "--bench" => args.bench = true,
            "--route" => {
                if let Some(val) = raw.get(i + 1) {
                    args.route.clone_from(val);
                    i += 1;
                }
            }
            other if other.starts_with("--route=") => {
                args.route = other.trim_start_matches("--route=").to_owned();
            }
            _ => {}
        }
        i += 1;
    }
    args
}

fn run_headless_check() -> ExitCode {
    let mut ctrl = ShowcaseController::new("/counter", true);
    let report = ctrl.verify_all_16_routes();
    println!("Fyre GPUI 16-Route Headless Verification");
    println!("========================================");
    for r in &report.results {
        let status = if r.passed { "PASS" } else { "FAIL" };
        let note = if r.intentional_diagnostics { " (intentional lab)" } else { "" };
        println!(
            "[{status}] {:<18} nodes={:<4} diagnostics={:<2}{note}",
            r.path, r.node_count, r.diagnostics_count
        );
    }
    println!(
        "Total: {}/16 routes passed ({} nodes rendered)",
        report.results.iter().filter(|r| r.passed).count(),
        report.total_nodes()
    );
    if report.all_passed() { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

fn run_benchmarks() -> ExitCode {
    println!("Fyre GPUI Release Performance Benchmarks");
    println!("========================================");

    // 1. Cold modifier parse latency
    let sample_mod = ".flex() .flex_col() .gap(12) .p(16) .bg(#131b2e) .border_1() .border_color(#334155) .rounded(10) .shadow_md() .text_color(#f8fafc)";
    let cold_iters = 500usize;
    let t_cold = Instant::now();
    for i in 0..cold_iters {
        let parser = GpuiModifierParser::new();
        let _ = parser.parse_cached(sample_mod, i as u64);
    }
    let cold_us = (t_cold.elapsed().as_secs_f64() * 1_000_000.0) / cold_iters as f64;
    println!("1. Modifier cold parse (10-mod chain):       {cold_us:>8.2} µs/op");

    // 2. Warm 512-entry LRU hit latency
    let parser = GpuiModifierParser::new();
    let _ = parser.parse_cached(sample_mod, 1);
    let warm_iters = 20_000usize;
    let t_warm = Instant::now();
    for _ in 0..warm_iters {
        let _ = parser.parse_cached(sample_mod, 1);
    }
    let warm_us = (t_warm.elapsed().as_secs_f64() * 1_000_000.0) / warm_iters as f64;
    println!("2. Modifier LRU warm hit (512-entry):        {warm_us:>8.2} µs/op");

    // 3. 200-op incremental RenderCommit diff burst via crane-mock + FyreNodeStore
    let mut ctrl = ShowcaseController::new("/benchmark", false);
    let (burst_us, burst_ops) = ctrl.run_benchmark_burst();
    println!(
        "3. Atomic {burst_ops}-op RenderCommit burst:         {burst_us:>8.2} µs ({:.2} µs/op)",
        burst_us / burst_ops.max(1) as f64
    );

    // 4. 2,000-depth iterative FYRE_WIRE_V1 SubtreeNode encode + decode round-trip
    let mut leaf = WireSubtreeNode {
        id: 2000,
        kind: WireNodeKind::Element,
        tag_name: "Text".to_owned(),
        text_value: "deep-leaf".to_owned(),
        attributes: Vec::new(),
        resolved_style_statements: None,
        control_state: WireControlState::None,
        interaction_states: 0,
        children: Vec::new(),
    };
    for depth in (1..2000u64).rev() {
        leaf = WireSubtreeNode {
            id: depth,
            kind: WireNodeKind::Element,
            tag_name: "VStack".to_owned(),
            text_value: String::new(),
            attributes: Vec::new(),
            resolved_style_statements: None,
            control_state: WireControlState::None,
            interaction_states: 0,
            children: vec![leaf],
        };
    }
    let t_wire = Instant::now();
    let mut writer = WireWriter::new();
    writer.write_subtree_node(&leaf);
    let bytes = writer.into_bytes();
    let mut reader = WireReader::new(&bytes);
    let decoded = reader.read_subtree_node().expect("2000-depth decode must succeed");
    let wire_ms = t_wire.elapsed().as_secs_f64() * 1_000.0;
    assert_eq!(decoded.id, 1);
    let _subtree_check = FyreSubtreeNode {
        id: FyreNodeId(1),
        kind: FyreNodeKind::Element,
        tag: "VStack".to_owned(),
        text: String::new(),
        attributes: BTreeMap::new(),
        resolved_styles: Vec::new(),
        inline_style: None,
        control_state: None,
        interaction_states: fyre_bridge::FyreInteractionStates::default(),
        children: Vec::new(),
    };
    println!("4. 2,000-depth FYRE_WIRE_V1 round-trip:      {wire_ms:>8.2} ms ({} bytes)", bytes.len());

    // 5. Full 16-route navigation + VSS + modifier resolution sweep
    let t_sweep = Instant::now();
    let report = ctrl.verify_all_16_routes();
    let sweep_ms = t_sweep.elapsed().as_secs_f64() * 1_000.0;
    println!(
        "5. Full 16-route sweep ({} nodes):         {sweep_ms:>8.2} ms (all_passed={})",
        report.total_nodes(),
        report.all_passed()
    );

    if report.all_passed() { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

fn main() -> ExitCode {
    let cli = parse_cli_args();
    if cli.help {
        println!(
            "Fyre GPUI Native Showcase\n\nUsage:\n  fyre-gpui [--route /path] [--inspector] [--check] [--bench]\n"
        );
        return ExitCode::SUCCESS;
    }
    if cli.check {
        return run_headless_check();
    }
    if cli.bench {
        return run_benchmarks();
    }

    let initial_route = find_route(&cli.route)
        .map(|r| r.path.to_owned())
        .unwrap_or_else(|| "/counter".to_owned());
    let inspector_open = cli.inspector;

    Application::new().with_assets(showcase_asset_source()).run(move |cx| {
        cx.on_window_closed(|cx| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        cx.on_action(|_: &Quit, cx| cx.quit());
        cx.bind_keys([
            KeyBinding::new("cmd-q", Quit, None),
            KeyBinding::new("cmd-w", CloseWindow, None),
            KeyBinding::new("cmd-x", FyreCut, None),
            KeyBinding::new("cmd-c", FyreCopy, None),
            KeyBinding::new("cmd-v", FyrePaste, None),
            KeyBinding::new("cmd-a", FyreSelectAll, None),
            KeyBinding::new("cmd-i", ToggleInspector, None),
            KeyBinding::new("cmd-shift-t", ToggleColorScheme, None),
            KeyBinding::new("cmd-r", ReloadRoute, None),
            KeyBinding::new("cmd-[", GoBack, None),
            KeyBinding::new("cmd-]", GoForward, None),
        ]);

        cx.set_menus(vec![
            Menu {
                name: "Fyre GPUI".into(),
                items: vec![
                    MenuItem::os_submenu("Services", SystemMenuType::Services),
                    MenuItem::separator(),
                    MenuItem::action("Quit Fyre GPUI", Quit),
                ],
            },
            Menu {
                name: "File".into(),
                items: vec![MenuItem::action("Close Window", CloseWindow)],
            },
            Menu {
                name: "Edit".into(),
                items: vec![
                    MenuItem::os_action("Cut", FyreCut, OsAction::Cut),
                    MenuItem::os_action("Copy", FyreCopy, OsAction::Copy),
                    MenuItem::os_action("Paste", FyrePaste, OsAction::Paste),
                    MenuItem::separator(),
                    MenuItem::os_action("Select All", FyreSelectAll, OsAction::SelectAll),
                ],
            },
            Menu {
                name: "View".into(),
                items: vec![
                    MenuItem::action("Toggle Source Inspector", ToggleInspector),
                    MenuItem::action("Toggle Dark/Light Theme", ToggleColorScheme),
                    MenuItem::separator(),
                    MenuItem::action("Reload", ReloadRoute),
                ],
            },
            Menu {
                name: "History".into(),
                items: vec![
                    MenuItem::action("Back", GoBack),
                    MenuItem::action("Forward", GoForward),
                ],
            },
        ]);

        let bounds = Bounds::centered(None, size(px(1280.0), px(820.0)), cx);
        let route_clone = initial_route.clone();
        let _ = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(760.0), px(520.0))),
                titlebar: Some(TitlebarOptions {
                    title: Some("Fyre GPUI Showcase".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            move |window, cx| {
                cx.new(|cx| ShowcaseView::new_with_window(&route_clone, inspector_open, window, cx))
            },
        );
        cx.activate(true);
    });

    ExitCode::SUCCESS
}

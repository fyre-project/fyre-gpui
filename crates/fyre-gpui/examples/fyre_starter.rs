//! Minimal standalone Fyre GPUI starter demonstrating clean Layer-2-only linkage
//! (ZERO showcase or Layer-3 privacy crate dependencies) with native macOS menus,
//! window titlebar, keyboard shortcuts, and clean quit-on-close.
//!
//! Run interactively: `cargo run -p fyre-gpui --example fyre_starter`
//! Headless verify:   `cargo run -p fyre-gpui --example fyre_starter -- --check`

use std::sync::{Arc, Mutex};

use fyre_bridge::{
    FyreClientProfile, FyreHost, FyreInputEvent, FyreNodeId, LocalVmlMockHost, RenderOp,
    VSS_MEDIA_TYPE,
};
use fyre_gpui::{
    FyreCopy, FyreCut, FyreEngine, FyrePaste, FyreRootView, FyreSelectAll, parse_color_str,
};
use gpui::{
    AppContext, Application, Bounds, Context, FontWeight, InteractiveElement, IntoElement,
    KeyBinding, Menu, MenuItem, OsAction, ParentElement, Render, Styled, SystemMenuType,
    TitlebarOptions, Window, WindowBounds, WindowOptions, div, px, size,
};

gpui::actions!(fyre_starter, [StarterQuit, StarterCloseWindow]);

const STARTER_VSS: &str = r#"
@layer components {
    .shell { .flex(); .flex_col(); .gap(16); .p(28); .size_full(); }
    .hero  { .flex(); .flex_col(); .gap(10); .p(20); .bg(#131b2e); .border_1(); .border_color(#334155); .rounded(12); .shadow_md(); }
}
"#;

const STARTER_VML: &str = r#"<!doctype gpui+vml>
<vml>
  <head>
    <title>Fyre GPUI Starter</title>
    <link rel="stylesheet" type="text/gpui+vss" href="/styles/starter.vss" />
  </head>
  <body>
    <Div class="shell">
      <Div class="hero" style=".brand_ring(#ff5a1f)">
        <Heading level="1">Fyre GPUI Starter</Heading>
        <Text>GPU-accelerated VML 2.0 + VSS 1.0 rendered natively with Zed's GPUI.</Text>
        <BadgeCard title="Custom View" detail="Registered before engine.start()" />
        <HStack spacing="12">
          <Button id="btn-inc" variant="primary">Increment Counter</Button>
          <Text id="counter-val">Clicks: 0</Text>
        </HStack>
      </Div>
    </Div>
  </body>
</vml>"#;

struct StarterWindow {
    root: gpui::Entity<FyreRootView<LocalVmlMockHost>>,
}

impl Render for StarterWindow {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .on_action(|_: &StarterCloseWindow, window, _cx| {
                window.remove_window();
            })
            .child(self.root.clone())
    }
}

fn build_starter_engine() -> (Arc<Mutex<FyreEngine<LocalVmlMockHost>>>, fyre_bridge::FyreTabId) {
    let mut host = LocalVmlMockHost::new(FyreClientProfile::default());
    host.register_stylesheet("/styles/starter.vss", VSS_MEDIA_TYPE, STARTER_VSS);
    host.register_static_route("/hello", STARTER_VML);

    let clicks = Arc::new(Mutex::new(0u64));
    let clicks_cb = Arc::clone(&clicks);
    host.on_input(move |h, tab_id, ev| {
        if let FyreInputEvent::Activate { node_id } = ev
            && let Some(snap) = h.node_snapshot(tab_id)
            && snap.find_by_attr_id("btn-inc").is_some_and(|n| n.id == *node_id)
            && let Some(label) = snap.find_by_attr_id("counter-val")
            && let Some(text_node) = label.children.first()
        {
            let next = {
                let mut g = clicks_cb.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                *g += 1;
                *g
            };
            let _ = h.emit_ops(
                tab_id,
                vec![RenderOp::SetText {
                    node_id: text_node.id,
                    text: format!("Clicks: {next}"),
                }],
            );
        }
    });

    let mut engine = FyreEngine::new(host);

    // Register a custom view & custom modifier BEFORE engine.start() (`SPEC.md` §3.5).
    engine
        .register_view(
            "BadgeCard",
            None,
            Arc::new(|ctx, _w, _cx| {
                let title = ctx.node.attr("title").unwrap_or("Badge").to_owned();
                let detail = ctx.node.attr("detail").unwrap_or("").to_owned();
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .px(px(12.0))
                    .py(px(6.0))
                    .rounded(px(8.0))
                    .bg(parse_color_str("#1e293b").unwrap_or_else(gpui::black))
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
                    .child(
                        div()
                            .text_color(parse_color_str("#94a3b8").unwrap_or_else(gpui::white))
                            .child(detail),
                    )
                    .into_any_element()
            }),
        )
        .expect("register BadgeCard");

    engine
        .register_modifier(
            "brand_ring",
            None,
            Arc::new(|call, style| {
                if let Some(arg) = call.args.first()
                    && let Some(col) = fyre_gpui::parse_color_arg(arg)
                {
                    style.border_width = Some(2.0);
                    style.border_color = Some(col);
                    return Ok(());
                }
                Err("brand_ring expects a color".to_owned())
            }),
        )
        .expect("register brand_ring");

    engine.start().expect("publish immutable DialectManifest");
    let tab_id = engine.open_tab(Some("/hello"));
    (Arc::new(Mutex::new(engine)), tab_id)
}

fn main() {
    let check_only = std::env::args().any(|a| a == "--check");
    let (engine, tab_id) = build_starter_engine();

    if check_only {
        let mut guard = engine.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let manifest = guard.boot_manifest().expect("boot manifest").clone();
        assert_eq!(manifest.dialect, "gpui");
        assert!(manifest.elements.iter().any(|e| e.tag_name == "BadgeCard"));
        assert!(manifest.modifiers.iter().any(|m| m == "brand_ring"));
        let btn_id: FyreNodeId = guard
            .session(tab_id)
            .and_then(|s| s.store.find_by_attr_id("btn-inc"))
            .expect("btn-inc");
        guard.dispatch_input(tab_id, FyreInputEvent::Activate { node_id: btn_id });
        let label_id = guard
            .session(tab_id)
            .and_then(|s| s.store.find_by_attr_id("counter-val"))
            .expect("counter-val");
        let text = guard.session(tab_id).expect("session").store.text_content(label_id);
        assert_eq!(text, "Clicks: 1");
        println!(
            "fyre_starter OK: dialect={} elements={} modifiers={} label={text}",
            manifest.dialect,
            manifest.elements.len(),
            manifest.modifiers.len()
        );
        return;
    }

    Application::new().run(move |cx| {
        cx.on_window_closed(|cx| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        cx.on_action(|_: &StarterQuit, cx| cx.quit());
        cx.bind_keys([
            KeyBinding::new("cmd-q", StarterQuit, None),
            KeyBinding::new("cmd-w", StarterCloseWindow, None),
            KeyBinding::new("cmd-x", FyreCut, None),
            KeyBinding::new("cmd-c", FyreCopy, None),
            KeyBinding::new("cmd-v", FyrePaste, None),
            KeyBinding::new("cmd-a", FyreSelectAll, None),
        ]);
        cx.set_menus(vec![
            Menu {
                name: "Fyre GPUI Starter".into(),
                items: vec![
                    MenuItem::os_submenu("Services", SystemMenuType::Services),
                    MenuItem::separator(),
                    MenuItem::action("Quit Fyre GPUI Starter", StarterQuit),
                ],
            },
            Menu {
                name: "File".into(),
                items: vec![MenuItem::action("Close Window", StarterCloseWindow)],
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
        ]);

        let bounds = Bounds::centered(None, size(px(760.0), px(460.0)), cx);
        let _ = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(560.0), px(360.0))),
                titlebar: Some(TitlebarOptions {
                    title: Some("Fyre GPUI Starter".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            move |window, cx| {
                let root = cx.new(|cx| {
                    FyreRootView::new_with_window(Arc::clone(&engine), tab_id, window, cx)
                });
                cx.new(|_| StarterWindow { root })
            },
        );
        cx.activate(true);
    });
}

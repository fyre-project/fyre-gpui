//! Case-sensitive [`FyreElementRegistry`] for all 57 built-in GPUI PascalCase elements,
//! custom view/modifier/function extensibility, fault isolation (`FYRE-VIEW-001`),
//! O(1) typo hints (`FYRE-TAG-002`), and immutable boot-time `DialectManifest` generation (`SPEC.md` §3 & §7).

use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use fyre_bridge::{
    FYRE_DIALECT, FyreControlStateSchema, FyreDiagnostic, FyreDialectManifest,
    FyreElementDefinitionSpec, FyreNodeId, FyreTabId, VML_MEDIA_TYPE, VSS_MEDIA_TYPE, diag_codes,
};
use gpui::{AnyElement, App, Window};

use crate::modifiers::{CustomModifierEntry, CustomModifierHandler, GpuiResolvedStyle, builtin_modifier_names};
use crate::store::{FyreNode, FyreNodeStore};

/// Exact 8 lowercase VML Core reserved envelope tags (`SPEC.md` §3.2).
/// PascalCase `<Link>` and `<Title>` are NOT in this set and MUST be accepted!
pub const RESERVED_ENVELOPE_TAGS: [&str; 8] =
    ["vml", "head", "body", "script", "style", "link", "title", "meta"];

/// Render context passed to custom GPUI view builders (`SPEC.md` §7.1).
pub struct CustomViewContext<'a> {
    pub node: &'a FyreNode,
    pub store: &'a FyreNodeStore,
    pub style: &'a GpuiResolvedStyle,
    pub children: Vec<AnyElement>,
}

/// Non-throwing custom GPUI view builder closure.
pub type CustomViewBuilder =
    Arc<dyn Fn(&CustomViewContext<'_>, &mut Window, &mut App) -> AnyElement + Send + Sync>;

/// Throwing/fallible custom GPUI view builder closure isolated with `FYRE-VIEW-001`.
pub type ThrowingViewBuilder =
    Arc<dyn Fn(&CustomViewContext<'_>, &mut Window, &mut App) -> Result<AnyElement, String> + Send + Sync>;

/// Custom JS->Native RPC function handler (`SPEC.md` §7.4).
pub type NativeFunctionHandler =
    Arc<dyn Fn(FyreTabId, FyreNodeId, &str) -> Result<String, String> + Send + Sync>;

/// Lookup outcome on [`FyreElementRegistry`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TagLookupResult {
    /// Built-in or custom element matched with exact case sensitivity.
    Found,
    /// Unregistered tag name matched a registered tag ASCII case-insensitively (`FYRE-TAG-002`).
    CasingMismatch { suggestion: String },
    /// Completely unknown tag name (`FYRE-TAG-001`).
    Unknown,
}

/// Complete registry of built-in and custom GPUI elements, custom modifiers, and native functions.
pub struct FyreElementRegistry {
    builtins: HashMap<String, FyreElementDefinitionSpec>,
    custom_specs: HashMap<String, FyreElementDefinitionSpec>,
    custom_builders: HashMap<String, ThrowingViewBuilder>,
    /// O(1) ASCII-lowercase -> first canonical casing index (`SPEC.md` §3.4).
    case_index: HashMap<String, String>,
    /// LIFO stack of custom modifier handlers per modifier name (`SPEC.md` §7.2).
    custom_modifiers: HashMap<String, Vec<CustomModifierEntry>>,
    /// Atomic generation counter incremented on every custom modifier mutation (`SPEC.md` §6.2).
    modifier_generation: Arc<AtomicU64>,
    /// Registered native JS->Native RPC functions (`SPEC.md` §7.4).
    native_functions: HashMap<String, NativeFunctionHandler>,
    /// Boot-time immutability lock (`SPEC.md` §3.5).
    frozen: AtomicBool,
}

impl Default for FyreElementRegistry {
    fn default() -> Self {
        Self::with_gpui_builtins()
    }
}

impl FyreElementRegistry {
    /// Creates a registry populated with all 57 built-in exact PascalCase GPUI elements.
    #[must_use]
    pub fn with_gpui_builtins() -> Self {
        let mut reg = Self {
            builtins: HashMap::new(),
            custom_specs: HashMap::new(),
            custom_builders: HashMap::new(),
            case_index: HashMap::new(),
            custom_modifiers: HashMap::new(),
            modifier_generation: Arc::new(AtomicU64::new(1)),
            native_functions: HashMap::new(),
            frozen: AtomicBool::new(false),
        };
        for spec in builtin_gpui_element_specs() {
            reg.insert_case_index(&spec.tag_name);
            reg.builtins.insert(spec.tag_name.clone(), spec);
        }
        reg
    }

    /// Returns the atomic `modifier_generation` counter for LRU cache keying.
    #[must_use]
    pub fn modifier_generation(&self) -> u64 {
        self.modifier_generation.load(Ordering::Acquire)
    }

    /// Returns whether the boot-time manifest has been frozen (`SPEC.md` §3.5).
    #[must_use]
    pub fn is_frozen(&self) -> bool {
        self.frozen.load(Ordering::Acquire)
    }

    /// Validates a dialect element tag name against `SPEC.md` §3.2–§3.4 rules.
    /// Rejects ONLY the 8 exact lowercase reserved envelope tags; accepts PascalCase `<Link>` & `<Title>`.
    pub fn validate_tag_name(tag_name: &str) -> Result<(), FyreDiagnostic> {
        if tag_name.is_empty()
            || tag_name.as_bytes()[0].is_ascii_digit()
            || tag_name.bytes().any(|b| b <= 0x20 || b == 0x7F)
        {
            return Err(FyreDiagnostic::warning(
                diag_codes::TAG_CONTEXT,
                format!("Invalid dialect element tag name '{tag_name}'."),
            ));
        }
        if RESERVED_ENVELOPE_TAGS.contains(&tag_name) {
            return Err(FyreDiagnostic::warning(
                diag_codes::TAG_CONTEXT,
                format!("Cannot register reserved lowercase VML envelope tag '<{tag_name}>'."),
            ));
        }
        Ok(())
    }

    /// Registers a non-throwing custom GPUI view (`SPEC.md` §7.1). Must be called before `start()`.
    pub fn register_view(
        &mut self,
        tag_name: impl Into<String>,
        descriptor: Option<FyreElementDefinitionSpec>,
        builder: CustomViewBuilder,
    ) -> Result<(), FyreDiagnostic> {
        let wrapped: ThrowingViewBuilder = Arc::new(move |ctx, window, cx| Ok(builder(ctx, window, cx)));
        self.register_throwing_view(tag_name, descriptor, wrapped)
    }

    /// Registers a fallible/throwing custom GPUI view with `catch_unwind` + `Result` fault isolation (`FYRE-VIEW-001`).
    pub fn register_throwing_view(
        &mut self,
        tag_name: impl Into<String>,
        descriptor: Option<FyreElementDefinitionSpec>,
        builder: ThrowingViewBuilder,
    ) -> Result<(), FyreDiagnostic> {
        let tag = tag_name.into();
        if self.is_frozen() {
            return Err(FyreDiagnostic::warning(
                diag_codes::TAG_CONTEXT,
                format!("Cannot register custom view '<{tag}>' after engine.start() froze the boot manifest."),
            ));
        }
        Self::validate_tag_name(&tag)?;
        let mut spec = descriptor.unwrap_or_else(|| FyreElementDefinitionSpec {
            tag_name: tag.clone(),
            ..Default::default()
        });
        spec.tag_name.clone_from(&tag);
        self.insert_case_index(&tag);
        self.custom_specs.insert(tag.clone(), spec);
        self.custom_builders.insert(tag, builder);
        Ok(())
    }

    /// Registers a custom GPUI modifier in LIFO order and atomically increments `modifier_generation` (`SPEC.md` §7.2).
    pub fn register_modifier(
        &mut self,
        name: impl Into<String>,
        allowed_tags: Option<Vec<String>>,
        handler: CustomModifierHandler,
    ) -> Result<(), FyreDiagnostic> {
        let mod_name = name.into();
        if self.is_frozen() {
            return Err(FyreDiagnostic::warning(
                diag_codes::MOD_CONTEXT_MISMATCH,
                format!("Cannot register custom modifier '{mod_name}' after engine.start()."),
            ));
        }
        if mod_name.trim().is_empty() {
            return Err(FyreDiagnostic::warning(
                diag_codes::MOD_INVALID_ARG,
                "Custom modifier name must not be empty.",
            ));
        }
        self.custom_modifiers
            .entry(mod_name)
            .or_default()
            .push(CustomModifierEntry { allowed_tags, handler });
        self.modifier_generation.fetch_add(1, Ordering::AcqRel);
        Ok(())
    }

    /// Registers a JS->Native RPC function (`SPEC.md` §7.4).
    pub fn register_function(
        &mut self,
        name: impl Into<String>,
        handler: NativeFunctionHandler,
    ) -> Result<(), FyreDiagnostic> {
        let fn_name = name.into();
        if self.is_frozen() {
            return Err(FyreDiagnostic::warning(
                diag_codes::TAG_CONTEXT,
                format!("Cannot register native function '{fn_name}' after engine.start()."),
            ));
        }
        if fn_name.trim().is_empty() {
            return Err(FyreDiagnostic::warning(
                diag_codes::MOD_INVALID_ARG,
                "Native function name must not be empty.",
            ));
        }
        self.native_functions.insert(fn_name, handler);
        Ok(())
    }

    /// Invokes a registered native RPC function, returning a structured error for unknown names.
    pub fn invoke_function(
        &self,
        tab_id: FyreTabId,
        node_id: FyreNodeId,
        name: &str,
        arg_json: &str,
    ) -> Result<String, String> {
        let Some(handler) = self.native_functions.get(name) else {
            return Err(format!("Native function '{name}' is not registered"));
        };
        handler(tab_id, node_id, arg_json)
    }

    /// Performs exact case-sensitive lookup + O(1) case-insensitive typo hint (`FYRE-TAG-001` / `FYRE-TAG-002`).
    #[must_use]
    pub fn lookup(&self, tag_name: &str) -> TagLookupResult {
        if self.custom_specs.contains_key(tag_name) || self.builtins.contains_key(tag_name) {
            return TagLookupResult::Found;
        }
        if let Some(canonical) = self.case_index.get(&tag_name.to_ascii_lowercase()) {
            return TagLookupResult::CasingMismatch { suggestion: canonical.clone() };
        }
        TagLookupResult::Unknown
    }

    /// O(1) ASCII case-insensitive canonical casing suggestion (`SPEC.md` §3.2).
    #[must_use]
    pub fn suggest(&self, tag_name: &str) -> Option<&str> {
        self.case_index.get(&tag_name.to_ascii_lowercase()).map(String::as_str)
    }

    /// Returns the element definition spec (custom overrides built-in).
    #[must_use]
    pub fn element_spec(&self, tag_name: &str) -> Option<&FyreElementDefinitionSpec> {
        self.custom_specs.get(tag_name).or_else(|| self.builtins.get(tag_name))
    }

    /// Returns whether a custom view builder is registered for `tag_name`.
    #[must_use]
    pub fn has_custom_builder(&self, tag_name: &str) -> bool {
        self.custom_builders.contains_key(tag_name)
    }

    /// Invokes a custom view builder with full `catch_unwind` + `Result` fault isolation (`FYRE-VIEW-001`).
    pub fn render_custom_view(
        &self,
        tag_name: &str,
        ctx: &CustomViewContext<'_>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Result<AnyElement, FyreDiagnostic>> {
        let builder = self.custom_builders.get(tag_name)?;
        let node_id = ctx.node.id;
        let result = catch_unwind(AssertUnwindSafe(|| builder(ctx, window, cx)));
        match result {
            Ok(Ok(el)) => Some(Ok(el)),
            Ok(Err(err)) => Some(Err(
                FyreDiagnostic::error(
                    diag_codes::VIEW_FAULT,
                    format!("Custom view '<{tag_name}>' returned error: {err}"),
                )
                .with_node(node_id),
            )),
            Err(panic_payload) => {
                let msg = panic_payload
                    .downcast_ref::<&str>()
                    .copied()
                    .or_else(|| panic_payload.downcast_ref::<String>().map(String::as_str))
                    .unwrap_or("unknown panic");
                Some(Err(
                    FyreDiagnostic::error(
                        diag_codes::VIEW_FAULT,
                        format!("Custom view '<{tag_name}>' panicked: {msg}"),
                    )
                    .with_node(node_id),
                ))
            }
        }
    }

    /// Exposes the registered custom modifiers map for [`crate::modifiers::GpuiModifierParser`].
    #[must_use]
    pub fn custom_modifiers(&self) -> &HashMap<String, Vec<CustomModifierEntry>> {
        &self.custom_modifiers
    }

    /// Returns the sorted names of all registered custom modifiers.
    #[must_use]
    pub fn custom_modifier_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.custom_modifiers.keys().cloned().collect();
        names.sort();
        names
    }

    /// Returns the total number of registered elements (built-in + custom overrides/additions).
    #[must_use]
    pub fn element_count(&self) -> usize {
        let mut keys: Vec<&str> = self
            .builtins
            .keys()
            .chain(self.custom_specs.keys())
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        keys.dedup();
        keys.len()
    }

    /// Builds the complete boot-time [`FyreDialectManifest`] and freezes the registry (`SPEC.md` §3.5).
    #[must_use]
    pub fn freeze_boot_manifest(&self, capability_ids: Vec<String>) -> FyreDialectManifest {
        self.frozen.store(true, Ordering::Release);
        self.build_manifest(capability_ids)
    }

    /// Builds a [`FyreDialectManifest`] snapshot without mutating the freeze state.
    #[must_use]
    pub fn build_manifest(&self, mut capability_ids: Vec<String>) -> FyreDialectManifest {
        let mut elements: Vec<FyreElementDefinitionSpec> = Vec::new();
        let mut builtin_keys: Vec<&String> = self.builtins.keys().collect();
        builtin_keys.sort();
        for key in builtin_keys {
            if let Some(custom) = self.custom_specs.get(key) {
                elements.push(custom.clone());
            } else if let Some(b) = self.builtins.get(key) {
                elements.push(b.clone());
            }
        }
        let mut custom_only_keys: Vec<&String> =
            self.custom_specs.keys().filter(|k| !self.builtins.contains_key(*k)).collect();
        custom_only_keys.sort();
        for key in custom_only_keys {
            if let Some(c) = self.custom_specs.get(key) {
                elements.push(c.clone());
            }
        }

        let mut modifiers = builtin_modifier_names();
        modifiers.extend(self.custom_modifiers.keys().cloned());
        modifiers.sort();
        modifiers.dedup();

        let mut native_functions: Vec<String> = self.native_functions.keys().cloned().collect();
        native_functions.sort();
        capability_ids.sort();
        capability_ids.dedup();

        FyreDialectManifest {
            dialect: FYRE_DIALECT.to_owned(),
            content_type: VML_MEDIA_TYPE.to_owned(),
            vss_media_type: VSS_MEDIA_TYPE.to_owned(),
            elements,
            modifiers,
            native_functions,
            capability_ids,
        }
    }

    fn insert_case_index(&mut self, tag_name: &str) {
        let lower = tag_name.to_ascii_lowercase();
        // Per SPEC.md §3.4: first canonical casing wins in O(1) suggest(name) index.
        self.case_index.entry(lower).or_insert_with(|| tag_name.to_owned());
    }
}

#[allow(clippy::too_many_arguments)]
fn spec(
    tag: &str,
    observed: &[&str],
    form: bool,
    schema: FyreControlStateSchema,
    role: &str,
    slots: &[&str],
    ctx_mods: bool,
    events: &[&str],
) -> FyreElementDefinitionSpec {
    FyreElementDefinitionSpec {
        tag_name: tag.to_owned(),
        observed_attributes: observed.iter().copied().map(str::to_owned).collect(),
        form_associated: form,
        control_state_schema: schema,
        default_aria_role: role.to_owned(),
        template_slots: slots.iter().copied().map(str::to_owned).collect(),
        context_specific_modifiers: ctx_mods,
        js_properties: observed.iter().copied().map(str::to_owned).collect(),
        js_methods: Vec::new(),
        dispatched_events: events.iter().copied().map(str::to_owned).collect(),
    }
}

/// Complete catalog of all **57** built-in PascalCase GPUI elements (`SPEC.md` §3 & prompt catalog).
#[must_use]
pub fn builtin_gpui_element_specs() -> Vec<FyreElementDefinitionSpec> {
    use FyreControlStateSchema as S;
    vec![
        // Layout & Containers
        spec("Div", &["id", "class", "style"], false, S::None, "generic", &[], false, &["click"]),
        spec("VStack", &["spacing", "alignment", "gap"], false, S::None, "group", &[], false, &[]),
        spec("HStack", &["spacing", "alignment", "gap"], false, S::None, "group", &[], false, &[]),
        spec("ZStack", &["alignment"], false, S::None, "group", &[], false, &[]),
        spec("Flex", &["direction", "wrap", "gap", "justify", "items"], false, S::None, "group", &[], false, &[]),
        spec("Grid", &["columns", "gap"], false, S::None, "grid", &[], false, &[]),
        spec("Card", &["title", "subtitle", "variant"], false, S::None, "region", &["header", "footer"], false, &[]),
        spec("GroupBox", &["label", "title"], false, S::None, "group", &["label"], false, &[]),
        spec("Section", &["header", "footer"], false, S::None, "region", &["header", "footer"], false, &[]),
        spec("ScrollView", &["axis", "showsIndicators"], false, S::None, "region", &[], false, &["scroll"]),
        spec("UniformList", &["itemHeight", "selection"], false, S::Selection, "list", &[], false, &["select"]),
        spec("List", &["selection", "selectable"], false, S::Selection, "list", &[], false, &["select"]),
        spec("Table", &["selection", "striped"], false, S::Selection, "table", &[], false, &["select"]),
        spec("TableColumn", &["title", "width", "align"], false, S::None, "columnheader", &[], false, &[]),
        spec("TableRow", &["value", "selected"], false, S::None, "row", &[], false, &["click"]),
        spec("Form", &["action", "method"], false, S::None, "form", &[], false, &["submit"]),
        spec("DisclosureGroup", &["label", "isExpanded"], false, S::Checked, "group", &["label"], false, &["toggle"]),
        spec("TabView", &["selection", "selected"], false, S::Selection, "tablist", &[], false, &["change"]),
        spec("Tab", &["value", "title", "icon", "selected"], false, S::None, "tab", &[], false, &["select"]),
        spec("NavigationStack", &["title"], false, S::None, "navigation", &["toolbar"], false, &[]),
        spec("NavigationSplitView", &["sidebarWidth"], false, S::None, "navigation", &["sidebar", "detail"], false, &[]),
        spec("NavigationLink", &["destination", "href", "presentation"], false, S::None, "link", &[], false, &["navigate"]),
        spec("Modal", &["open", "title", "presentation"], false, S::None, "dialog", &["footer"], false, &["dismiss"]),
        spec("Dialog", &["open", "title", "kind"], false, S::None, "alertdialog", &["actions"], false, &["confirm", "cancel"]),
        spec("Popover", &["open", "anchor"], false, S::None, "dialog", &["content"], false, &["dismiss"]),
        spec("Tooltip", &["text", "placement"], false, S::None, "tooltip", &[], false, &[]),
        spec("Spacer", &["minLength"], false, S::None, "presentation", &[], false, &[]),
        spec("Divider", &["orientation"], false, S::None, "separator", &[], false, &[]),
        // Typography & Content
        spec("Text", &["context", "lines", "truncate"], false, S::None, "text", &[], false, &[]),
        spec("Heading", &["level"], false, S::None, "heading", &[], false, &[]),
        spec("Label", &["icon", "for"], false, S::None, "label", &["icon"], false, &[]),
        spec("Badge", &["variant", "color"], false, S::None, "status", &[], false, &[]),
        // Controls & Inputs
        spec("Button", &["variant", "role", "disabled", "action", "href"], false, S::None, "button", &[], false, &["click"]),
        spec("Link", &["href", "destination", "target"], false, S::None, "link", &[], false, &["click", "navigate"]),
        spec("Checkbox", &["checked", "disabled", "label", "name"], true, S::Checked, "checkbox", &[], false, &["change"]),
        spec("Toggle", &["isOn", "checked", "disabled", "label", "name"], true, S::Checked, "switch", &[], false, &["change"]),
        spec("Switch", &["isOn", "checked", "disabled", "label", "name"], true, S::Checked, "switch", &[], false, &["change"]),
        spec("Radio", &["checked", "value", "group", "name", "disabled"], true, S::Checked, "radio", &[], false, &["change"]),
        spec("Slider", &["value", "min", "max", "step", "in", "disabled", "name"], true, S::Numeric, "slider", &[], false, &["input", "change"]),
        spec("Stepper", &["value", "min", "max", "step", "in", "disabled", "name"], true, S::Numeric, "spinbutton", &[], false, &["change"]),
        spec("Picker", &["selection", "value", "options", "disabled", "name"], true, S::Selection, "combobox", &[], false, &["change"]),
        spec("TextField", &["value", "placeholder", "disabled", "readonly", "name"], true, S::Text, "textbox", &[], false, &["input", "change", "submit"]),
        spec("SecureField", &["value", "placeholder", "disabled", "name"], true, S::Text, "textbox", &[], false, &["input", "change", "submit"]),
        spec("TextEditor", &["value", "placeholder", "rows", "disabled", "name"], true, S::Text, "textbox", &[], false, &["input", "change"]),
        // Indicators & Feedback
        spec("ProgressView", &["value", "total", "max", "indeterminate"], false, S::Numeric, "progressbar", &[], false, &[]),
        spec("Gauge", &["value", "min", "max", "label"], false, S::Numeric, "meter", &[], false, &[]),
        spec("Spinner", &["size", "label", "active"], false, S::None, "status", &[], false, &[]),
        // Graphics, Shapes & Media
        spec("Canvas", &["width", "height", "kind", "data"], false, S::None, "img", &[], true, &[]),
        spec("Rectangle", &["width", "height", "fill", "stroke"], false, S::None, "img", &[], true, &[]),
        spec("RoundedRectangle", &["width", "height", "cornerRadius", "fill", "stroke"], false, S::None, "img", &[], true, &[]),
        spec("Circle", &["size", "radius", "fill", "stroke"], false, S::None, "img", &[], true, &[]),
        spec("Capsule", &["width", "height", "fill", "stroke"], false, S::None, "img", &[], true, &[]),
        spec("Image", &["src", "alt", "width", "height"], false, S::None, "img", &[], true, &[]),
        spec("AsyncImage", &["src", "alt", "width", "height"], false, S::None, "img", &["phase.empty", "phase.success", "phase.failure"], true, &["load", "error"]),
        spec("Svg", &["src", "path", "width", "height", "color", "alt"], false, S::None, "img", &[], true, &[]),
        spec("FontFace", &["family", "src", "weight", "style", "display"], false, S::None, "none", &[], false, &["load", "error"]),
        spec("ContentUnavailableView", &["title", "description", "icon"], false, S::None, "status", &["actions"], false, &[]),
    ]
}

//! Checks `plugin.toml`, `settings.schema.json` and `icon.svg` against the
//! rules the IDE applies when it loads a plugin.
//!
//! The host rejects a package as a whole on the first invalid contribution, and
//! the failure only shows up in Settings › Plugins after installing, so the
//! rules are repeated here: a mistake fails `cargo test` instead of a UI.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use openidea_plugin_ij_lsp::settings;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// `[a-z0-9][a-z0-9._-]*`, at most 64 chars — commands, settings pages, themes.
fn item_id_ok(id: &str) -> bool {
    let first = id.chars().next().is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    let rest = id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_' | '.'));
    first && rest && id.len() <= 64
}

/// `a-z0-9-_` in dot-separated parts, at most 64 chars — plugin ids.
fn plugin_id_ok(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id.split('.').all(|part| {
            !part.is_empty()
                && part.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_'))
        })
}

/// Every top-level key `Raw` in `ide-extension` accepts; anything else is an
/// error there, so a typo here must not pass silently.
const TOP_LEVEL: &[&str] = &[
    "id",
    "name",
    "version",
    "description",
    "description-file",
    "authors",
    "homepage",
    "license",
    "change-notes",
    "change-notes-file",
    "categories",
    "icon",
    "icon-dark",
    "engines",
    "openidea-api",
    "wasm",
    "activation",
    "capabilities",
    "permissions",
    "depends",
    "extension-points",
    "contributes",
];

const CONTRIBUTES: &[&str] = &[
    "commands",
    "menus",
    "settings",
    "languages",
    "providers",
    "views",
    "keymaps",
    "fileTemplates",
    "fileIcons",
    "markerIcons",
    "snippets",
    "skills",
    "runConfigurations",
    "searchCategories",
    "mcpTools",
    "endpoints",
    "javaAgents",
    "customEditors",
];

/// Menu ids `ui_points::MENU_IDS` accepts.
const MENUS: &[&str] = &[
    "editor.context",
    "projectView.context",
    "editorTab.context",
    "tools",
    "viewItem.context",
    "commit.message",
    "editor.title",
    "mainToolbar",
    "problems.context",
    "searchResults.context",
    "services.context",
    "services.toolbar",
    "openIn",
];

/// Elements `icons::ELEMENTS` keeps; anything else fails the SVG.
const SVG_ELEMENTS: &[&str] = &[
    "svg",
    "g",
    "path",
    "circle",
    "ellipse",
    "line",
    "polyline",
    "polygon",
    "rect",
    "defs",
    "lineargradient",
    "radialgradient",
    "stop",
    "clippath",
    "mask",
    "use",
    "symbol",
    "pattern",
    "text",
    "tspan",
    "filter",
    "fegaussianblur",
    "feoffset",
    "feblend",
    "fecolormatrix",
    "feflood",
    "fecomposite",
    "femerge",
    "femergenode",
    "fedropshadow",
];

fn manifest() -> toml::Table {
    let text = std::fs::read_to_string(root().join("plugin.toml")).expect("plugin.toml");
    toml::from_str(&text).expect("plugin.toml parses")
}

fn declarations<'a>(table: &'a toml::Table, point: &str) -> &'a Vec<toml::Value> {
    table
        .get("contributes")
        .and_then(|c| c.as_table())
        .and_then(|c| c.get(point))
        .and_then(|v| v.as_array())
        .unwrap_or_else(|| panic!("contributes.{point} is an array of tables"))
}

#[test]
fn identity_and_top_level_keys() {
    let m = manifest();
    for key in m.keys() {
        assert!(TOP_LEVEL.contains(&key.as_str()), "unknown top-level key {key:?} — the host rejects the package");
    }
    let id = m["id"].as_str().expect("id");
    assert!(plugin_id_ok(id), "invalid plugin id {id:?}");
    for required in ["name", "version", "description"] {
        assert!(m.contains_key(required), "{required} is required");
    }
    let engine = m["engines"].as_table().expect("engines").get("openidea").and_then(|v| v.as_str());
    assert!(engine.is_some_and(|e| e.starts_with('^')), "engines.openidea is a semver requirement");
    // The manifest build writes this file, so a missing one means the build was skipped.
    let wasm = root().join(m["wasm"].as_str().expect("wasm"));
    let bytes = std::fs::read(&wasm).unwrap_or_else(|e| panic!("{}: {e}", wasm.display()));
    assert_eq!(&bytes[..4], b"\0asm", "{} is not a WebAssembly module", wasm.display());
}

#[test]
fn every_contribution_point_exists() {
    let m = manifest();
    let contributes = m["contributes"].as_table().expect("contributes").keys().cloned().collect::<Vec<_>>();
    for point in contributes {
        assert!(CONTRIBUTES.contains(&point.as_str()), "unknown contribution point contributes.{point}");
    }
}

#[test]
fn commands_are_well_formed_and_unique() {
    let m = manifest();
    let mut seen = BTreeSet::new();
    for command in declarations(&m, "commands") {
        let id = command["id"].as_str().expect("command id");
        assert!(item_id_ok(id), "invalid command id {id:?}");
        assert!(seen.insert(id.to_owned()), "duplicate command id {id:?}");
        let title = command["title"].as_str().expect("command title");
        assert!(!title.trim().is_empty() && title.len() <= 256, "command {id:?} needs a title of 1–256 bytes");
        if let Some(category) = command.get("category").and_then(|v| v.as_str()) {
            assert!(category.len() <= 256, "command {id:?}: category longer than 256 bytes");
        }
    }
    assert!(!seen.is_empty(), "the plugin needs at least one command");
}

#[test]
fn menus_name_declared_commands() {
    let m = manifest();
    let declared: BTreeSet<&str> = declarations(&m, "commands")
        .iter()
        .filter_map(|c| c.get("id").and_then(|v| v.as_str()))
        .collect();
    for menu in declarations(&m, "menus") {
        let name = menu["menu"].as_str().expect("menu name");
        assert!(MENUS.contains(&name), "unknown menu {name:?}");
        let command = menu["command"].as_str().expect("menu command");
        assert!(declared.contains(command), "menu {name:?} names {command:?}, which is not declared");
    }
}

#[test]
fn every_command_the_code_handles_is_declared() {
    // A command the manifest declares but the code does not answer would fail
    // only when the user clicks it; one the code answers but the manifest omits
    // can never be reached at all.
    let m = manifest();
    let declared: BTreeSet<String> = declarations(&m, "commands")
        .iter()
        .filter_map(|c| c.get("id").and_then(|v| v.as_str()).map(str::to_owned))
        .collect();
    let handled: BTreeSet<String> = openidea_plugin_ij_lsp::commands::ALL.iter().map(|id| (*id).to_owned()).collect();
    assert_eq!(declared, handled, "plugin.toml and src/commands.rs disagree about the command list");
}

#[test]
fn settings_keys_match_the_code() {
    // Only what the plugin itself owns: everything else about the server lives in
    // `ij-lsp`'s own `settings.json` and is edited through its control page, so a
    // key here would be a second copy that silently loses.
    let declared = [settings::AUTO_START];
    let text = std::fs::read_to_string(root().join("settings.schema.json")).expect("settings.schema.json");
    let schema: serde_json::Value = serde_json::from_str(&text).expect("settings.schema.json parses");
    let properties = schema["properties"].as_object().expect("properties");
    // A key the code reads but the schema never shows would always fall back to
    // its default; a key the schema shows but the code ignores would do nothing.
    for key in properties.keys() {
        assert!(declared.contains(&key.as_str()), "{key} is in the schema but no code reads it");
    }
    for key in declared {
        assert!(properties.contains_key(key), "{key} is read but missing from settings.schema.json");
    }
    for (key, field) in properties {
        let kind = field["type"].as_str().unwrap_or_else(|| panic!("{key}: type"));
        let default = &field["default"];
        let matches = match kind {
            "boolean" => default.is_boolean(),
            "string" => default.is_string(),
            "number" => default.is_number(),
            "integer" => default.as_i64().is_some(),
            other => panic!("{key}: unsupported setting type {other:?}"),
        };
        assert!(matches, "{key}: the default does not match its type {kind}");
        if let Some(values) = field.get("enum") {
            assert_eq!(kind, "string", "{key}: enum is only for string settings");
            let listed: Vec<&str> = values.as_array().expect("enum array").iter().filter_map(|v| v.as_str()).collect();
            assert!(!listed.is_empty() && listed.len() <= 100, "{key}: enum lists 1–100 strings");
            assert!(
                listed.contains(&default.as_str().unwrap_or_default()),
                "{key}: the default is not one of the enum values"
            );
        }
    }
}

#[test]
fn the_icon_is_an_allow_listed_svg() {
    let path = root().join("icon.svg");
    let svg = std::fs::read_to_string(&path).expect("icon.svg");
    assert!(svg.len() <= 16 << 10, "a plugin icon is at most 16 KiB");
    assert_eq!(svg.matches("<svg").count(), 1, "exactly one <svg> element");
    for chunk in svg.split('<').skip(1) {
        let name: String =
            chunk.chars().take_while(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_lowercase();
        if name.is_empty() || chunk.starts_with('/') || chunk.starts_with('!') || chunk.starts_with('?') {
            continue;
        }
        assert!(SVG_ELEMENTS.contains(&name.as_str()), "element <{name}> is stripped by the sanitiser");
    }
}

#[test]
fn capabilities_are_parsable_and_explained() {
    let m = manifest();
    let capabilities = m["capabilities"].as_table().expect("capabilities");
    let mut all: Vec<&str> = Vec::new();
    for kind in ["required", "optional"] {
        if let Some(list) = capabilities.get(kind).and_then(|v| v.as_array()) {
            for value in list {
                all.push(value.as_str().unwrap_or_else(|| panic!("capabilities.{kind} holds strings")));
            }
        }
    }
    for capability in &all {
        if let Some(path) = capability.strip_prefix("fs.read:").or_else(|| capability.strip_prefix("fs.write:")) {
            // The host compares these as text prefixes, so a relative path or a
            // bare filename silently grants nothing useful.
            assert!(
                path.starts_with("~/") || Path::new(path).is_absolute(),
                "{capability}: use an absolute path or ~/…"
            );
            assert!(!path.ends_with('/'), "{capability}: drop the trailing slash");
            // Grants are a literal prefix match against the path the plugin writes to,
            // so the two have to name the same directory. paths::default_app() in the
            // proxy builds `home/.openidea-ij-lsp`; a grant for anything else lets the
            // plugin install nothing while looking authorised.
            assert_eq!(
                path, "~/.openidea-ij-lsp",
                "{capability}: the plugin only writes ~/.openidea-ij-lsp"
            );
        }
    }
    let reasons = capabilities.get("reasons").and_then(|v| v.as_table());
    if let Some(reasons) = reasons {
        for (capability, reason) in reasons {
            assert!(all.contains(&capability.as_str()), "a reason for {capability:?}, which is not requested");
            let text = reason.as_str().expect("a reason is a string");
            assert!((1..=500).contains(&text.chars().count()), "{capability}: a reason is 1–500 characters");
        }
    }
}

// SPDX-License-Identifier: GPL-3.0-only

//! `storage-cli provider generate-config` writes a template whose keys are
//! the node's flags. These tests keep the template and the node's flags in
//! step: a flag added, renamed or re-defaulted without the template fails
//! here.

use std::collections::BTreeMap;

use clap::{ArgAction, CommandFactory};
use storage_provider_node::cli::Cli;

const TEMPLATE: &str =
    include_str!("../../crates/utils/storage-cli/src/provider/config-template.toml");

/// The table whose keys are for `storage-cli`, not for the node.
const SETTINGS_TABLE: &str = "settings";

/// Keys whose template value is the operator's setup, not the node's default:
/// the template puts the node's data in `~/.capacity`.
const NOT_THE_NODE_DEFAULT: [&str; 1] = ["storage_path"];

/// Every key of the template, with its commented keys uncommented, outside
/// `[settings]`, mapped to its value.
fn template_keys() -> BTreeMap<String, toml::Value> {
    let uncommented: String = TEMPLATE
        .lines()
        .map(|line| match line.strip_prefix("# ") {
            Some(rest)
                if rest.split_once(" = ").is_some_and(|(key, _)| {
                    !key.is_empty()
                        && key
                            .chars()
                            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
                }) =>
            {
                rest
            }
            _ => line,
        })
        .map(|line| format!("{line}\n"))
        .collect();
    let document: toml::Table = toml::from_str(&uncommented).expect("the template is TOML");
    let mut keys = BTreeMap::new();
    for (table, contents) in document {
        if table == SETTINGS_TABLE {
            continue;
        }
        for (key, value) in contents.as_table().expect("a table").clone() {
            assert!(
                keys.insert(key.clone(), value).is_none(),
                "duplicate key {key}"
            );
        }
    }
    keys
}

/// The node's flags as snake_case keys, with the default each flag has.
fn node_flags() -> BTreeMap<String, Option<String>> {
    Cli::command()
        .get_arguments()
        .filter_map(|arg| {
            let long = arg.get_long()?;
            if matches!(long, "help" | "version") {
                return None;
            }
            let default = match arg.get_action() {
                ArgAction::SetTrue => Some("false".to_string()),
                _ => arg
                    .get_default_values()
                    .first()
                    .map(|value| value.to_string_lossy().into_owned()),
            };
            Some((long.replace('-', "_"), default))
        })
        .collect()
}

#[test]
fn template_keys_are_the_node_flags() {
    let template: Vec<String> = template_keys().into_keys().collect();
    let flags: Vec<String> = node_flags().into_keys().collect();
    assert_eq!(template, flags);
}

#[test]
fn template_values_are_the_node_defaults() {
    let template = template_keys();
    for (key, default) in node_flags() {
        let Some(default) = default else { continue };
        if NOT_THE_NODE_DEFAULT.contains(&key.as_str()) {
            continue;
        }
        let Some(value) = template.get(&key) else {
            continue;
        };
        let shown = match value {
            toml::Value::String(text) => text.clone(),
            other => other.to_string(),
        };
        assert_eq!(shown, default, "template value of {key}");
    }
}

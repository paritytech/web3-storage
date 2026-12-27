// SPDX-License-Identifier: Apache-2.0

//! The provider config file: the template `generate-config` writes, and the
//! translation of a file into the flags of `storage-provider-node` that `run`
//! passes.
//!
//! The file has the zombienet layout: tables group keys, and every key
//! outside `[settings]` is the snake_case name of a node flag. Tables have
//! no meaning of their own.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::fmt;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::Value;

/// The config file `generate-config` writes. The tests of
/// `storage-provider-node` check its keys and defaults against the node's
/// flags.
pub const TEMPLATE: &str = include_str!("config-template.toml");

/// The provider's directory in the home directory. It contains the config
/// file, the keyfile and the data.
pub const ROOT_DIR: &str = ".capacity";

/// Config file name in [`ROOT_DIR`].
pub const CONFIG_FILE: &str = "provider.toml";

/// `keyfile` as the template and `generate-config` write it. `run` expands
/// the leading `~/`.
pub const DEFAULT_KEYFILE: &str = "~/.capacity/provider-key.json";

/// `storage_path` as the template and `generate-config` write it.
pub const DEFAULT_STORAGE_PATH: &str = "~/.capacity/provider-data";

/// `bind_addr` as the template writes it: the node's own default.
pub const DEFAULT_BIND_ADDR: &str = "0.0.0.0:3333";

/// The node binary's name, without the platform's executable suffix.
pub const NODE_BINARY: &str = "storage-provider-node";

/// The table whose keys are for `storage-cli`, not for the node.
const SETTINGS_TABLE: &str = "settings";

/// The home directory: `HOME`, or `USERPROFILE` on Windows.
pub fn home_dir() -> Result<PathBuf> {
    ["HOME", "USERPROFILE"]
        .iter()
        .find_map(|name| std::env::var_os(name).filter(|value| !value.is_empty()))
        .map(PathBuf::from)
        .ok_or_else(|| anyhow!("cannot find the home directory: HOME is not set"))
}

/// The directory that contains the provider's files.
pub fn root_dir(home: &Path) -> PathBuf {
    home.join(ROOT_DIR)
}

/// The config file `generate-config` and `run` use without a file argument.
pub fn default_config_path(home: &Path) -> PathBuf {
    root_dir(home).join(CONFIG_FILE)
}

/// `value` with a leading `~/` (or a lone `~`) replaced by `home`.
pub fn expand_tilde(value: &str, home: &Path) -> String {
    if value == "~" {
        return home.display().to_string();
    }
    match value.strip_prefix("~/") {
        Some(rest) => home.join(rest).display().to_string(),
        None => value.to_string(),
    }
}

/// `value` with every `{{VAR}}` replaced by the environment variable `VAR`.
/// A variable that `env` does not return is an error that names it. A `{{`
/// without a closing `}}` is left as it is.
pub fn expand_vars(value: &str, env: &dyn Fn(&str) -> Option<String>) -> Result<String> {
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(start) = rest.find("{{") {
        let Some(len) = rest[start + 2..].find("}}") else {
            break;
        };
        let name = rest[start + 2..start + 2 + len].trim();
        let replacement = env(name).ok_or_else(|| {
            anyhow!("environment variable `{name}` is not set (used as {{{{{name}}}}})")
        })?;
        out.push_str(&rest[..start]);
        out.push_str(&replacement);
        rest = &rest[start + 2 + len + 2..];
    }
    out.push_str(rest);
    Ok(out)
}

/// One key of a config file and the table it is in.
#[derive(Debug, PartialEq)]
pub struct Setting {
    /// The table name, or `None` for a key outside every table.
    pub table: Option<String>,
    /// The key as written.
    pub key: String,
    /// The value as written, before any expansion.
    pub value: Value,
}

/// The config file format, by file extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Toml,
    Json,
}

impl Format {
    /// JSON for a `.json` file, else TOML.
    pub fn of(path: &Path) -> Self {
        if path.extension() == Some(OsStr::new("json")) {
            Self::Json
        } else {
            Self::Toml
        }
    }
}

/// An object whose duplicate keys are an error, in file order. Neither
/// `serde_json::Value` nor a JSON parser reports a duplicate key by default.
struct Ordered<V>(Vec<(String, V)>);

fn read_map<'de, A: MapAccess<'de>, V: Deserialize<'de>>(
    mut map: A,
) -> Result<Vec<(String, V)>, A::Error> {
    let mut seen = HashSet::new();
    let mut entries = Vec::new();
    while let Some(key) = map.next_key::<String>()? {
        if !seen.insert(key.clone()) {
            return Err(de::Error::custom(format!("duplicate key `{key}`")));
        }
        entries.push((key, map.next_value()?));
    }
    Ok(entries)
}

impl<'de, V: Deserialize<'de>> Deserialize<'de> for Ordered<V> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct MapVisitor<V>(std::marker::PhantomData<V>);
        impl<'de, V: Deserialize<'de>> Visitor<'de> for MapVisitor<V> {
            type Value = Ordered<V>;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a table")
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Ordered<V>, A::Error> {
                read_map(map).map(Ordered)
            }
        }
        deserializer.deserialize_map(MapVisitor(std::marker::PhantomData))
    }
}

/// A top-level entry: a table, or a key outside every table.
enum Entry {
    Table(Vec<(String, Value)>),
    Key(Value),
}

impl<'de> Deserialize<'de> for Entry {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct EntryVisitor;
        impl<'de> Visitor<'de> for EntryVisitor {
            type Value = Entry;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a table or a value")
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Entry, A::Error> {
                read_map(map).map(Entry::Table)
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Entry, A::Error> {
                Value::deserialize(de::value::SeqAccessDeserializer::new(seq)).map(Entry::Key)
            }
            fn visit_bool<E>(self, v: bool) -> Result<Entry, E> {
                Ok(Entry::Key(Value::Bool(v)))
            }
            fn visit_i64<E>(self, v: i64) -> Result<Entry, E> {
                Ok(Entry::Key(v.into()))
            }
            fn visit_u64<E>(self, v: u64) -> Result<Entry, E> {
                Ok(Entry::Key(v.into()))
            }
            fn visit_f64<E>(self, v: f64) -> Result<Entry, E> {
                Ok(Entry::Key(Value::from(v)))
            }
            fn visit_str<E>(self, v: &str) -> Result<Entry, E> {
                Ok(Entry::Key(Value::String(v.to_string())))
            }
        }
        deserializer.deserialize_any(EntryVisitor)
    }
}

/// The keys of a config file in file order. A key that appears twice, in one
/// table or in two, is an error that names it.
pub fn parse(text: &str, format: Format) -> Result<Vec<Setting>> {
    let entries: Ordered<Entry> = match format {
        Format::Toml => toml::from_str(text).context("invalid TOML")?,
        Format::Json => serde_json::from_str(text).context("invalid JSON")?,
    };
    let mut settings: Vec<Setting> = Vec::new();
    for (name, entry) in entries.0 {
        let (table, keys) = match entry {
            Entry::Table(keys) => (Some(name), keys),
            Entry::Key(value) => (None, vec![(name, value)]),
        };
        for (key, value) in keys {
            if let Some(first) = settings.iter().find(|s| s.key == key) {
                let place = |table: &Option<String>| match table {
                    Some(table) => format!("[{table}]"),
                    None => "the top level".to_string(),
                };
                bail!(
                    "duplicate key `{key}`: in {} and in {}",
                    place(&first.table),
                    place(&table)
                );
            }
            settings.push(Setting {
                table: table.clone(),
                key,
                value,
            });
        }
    }
    Ok(settings)
}

/// What `run` starts: the node binary's requested name or path, and the
/// flags to pass.
#[derive(Debug, PartialEq)]
pub struct NodeConfig {
    /// `command` from `[settings]`, expanded.
    pub command: Option<String>,
    /// One argument per flag: `--chain-rpc=ws://...`, or the bare flag of a
    /// `true` value.
    pub flags: Vec<String>,
}

/// Turn the keys of a config file into the node's flags. `{{VAR}}` and a
/// leading `~/` are expanded in every string value.
pub fn node_config(
    settings: Vec<Setting>,
    env: &dyn Fn(&str) -> Option<String>,
    home: &Path,
) -> Result<NodeConfig> {
    let expand = |key: &str, text: &str| -> Result<String> {
        let text = expand_vars(text, env).with_context(|| format!("in key `{key}`"))?;
        Ok(expand_tilde(&text, home))
    };
    let mut command = None;
    let mut flags = Vec::new();
    for Setting { table, key, value } in settings {
        if !key
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
            || key.starts_with('_')
        {
            bail!(
                "invalid key `{key}`: a key is a node flag name in snake_case, such as chain_rpc"
            );
        }
        if table.as_deref() == Some(SETTINGS_TABLE) {
            match (key.as_str(), &value) {
                ("command", Value::String(text)) => command = Some(expand(&key, text)?),
                ("command", _) => bail!("`command` in [settings] must be a string"),
                _ => bail!("unknown key `{key}` in [settings]; the only key is `command`"),
            }
            continue;
        }
        let flag = format!("--{}", key.replace('_', "-"));
        let text = |value: &Value| -> Result<String> {
            match value {
                Value::String(text) => expand(&key, text),
                Value::Number(number) => Ok(number.to_string()),
                other => {
                    bail!("key `{key}`: a list can contain only strings and numbers, got {other}")
                }
            }
        };
        match &value {
            Value::Bool(true) => flags.push(flag),
            Value::Bool(false) => {}
            Value::Array(items) => {
                if !items.is_empty() {
                    let items: Result<Vec<_>> = items.iter().map(text).collect();
                    flags.push(format!("{flag}={}", items?.join(",")));
                }
            }
            Value::String(_) | Value::Number(_) => flags.push(format!("{flag}={}", text(&value)?)),
            other => bail!("key `{key}`: expected a string, number, boolean or list, got {other}"),
        }
    }
    Ok(NodeConfig { command, flags })
}

/// The values of a config file that `register`, `update-settings` and
/// `deregister` use. A value is `None` when the file does not set it.
#[derive(Debug, Default, PartialEq)]
pub struct CliDefaults {
    /// `chain_rpc`.
    pub chain_rpc: Option<String>,
    /// `keyfile`, as an absolute path or relative to the working directory.
    pub keyfile: Option<PathBuf>,
    /// `key_scheme`, as written.
    pub key_scheme: Option<String>,
    /// `public_multiaddr`.
    pub public_multiaddr: Option<String>,
}

/// The [`CliDefaults`] in `settings`, expanded as `run` expands them: only
/// these four keys are read, so an unset `{{VAR}}` in another key does not
/// stop the command. `keyfile` resolves against `base`, the file's directory.
pub fn cli_defaults(
    settings: &[Setting],
    base: &Path,
    home: &Path,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<CliDefaults> {
    let string = |name: &str| -> Result<Option<String>> {
        let Some(setting) = settings
            .iter()
            .find(|s| s.key == name && s.table.as_deref() != Some(SETTINGS_TABLE))
        else {
            return Ok(None);
        };
        match &setting.value {
            Value::String(text) => Ok(Some(
                expand_vars(text, env).with_context(|| format!("in key `{name}`"))?,
            )),
            other => bail!("key `{name}` must be a string, got {other}"),
        }
    };
    Ok(CliDefaults {
        chain_rpc: string("chain_rpc")?,
        keyfile: string("keyfile")?.map(|value| base.join(expand_tilde(&value, home))),
        key_scheme: string("key_scheme")?,
        public_multiaddr: string("public_multiaddr")?,
    })
}

/// The node binary: `command` when it has a directory part (relative to
/// `config_dir`, where the node runs), else the first directory of `exe_dir`
/// and then `path_var` that contains it. Without `command`, [`NODE_BINARY`].
pub fn find_node(
    command: Option<&str>,
    config_dir: &Path,
    exe_dir: Option<&Path>,
    path_var: Option<&OsStr>,
) -> Result<PathBuf> {
    let name = command.unwrap_or(NODE_BINARY);
    let mut file_name = name.to_string();
    if !std::env::consts::EXE_SUFFIX.is_empty()
        && !file_name.ends_with(std::env::consts::EXE_SUFFIX)
    {
        file_name.push_str(std::env::consts::EXE_SUFFIX);
    }
    if Path::new(name).components().count() > 1 {
        let path = config_dir.join(&file_name);
        if path.is_file() {
            return Ok(path);
        }
        bail!("the node binary {} does not exist", path.display());
    }
    let mut searched: Vec<PathBuf> = exe_dir.into_iter().map(Path::to_path_buf).collect();
    if let Some(path_var) = path_var {
        searched.extend(std::env::split_paths(path_var));
    }
    searched
        .iter()
        .map(|dir| dir.join(&file_name))
        .find(|candidate| candidate.is_file())
        .ok_or_else(|| {
            anyhow!(
                "cannot find `{name}` next to storage-cli or in PATH; build it with `cargo build --release -p storage-provider-node`, or set `command` in [settings]"
            )
        })
}

/// `value` as a path, expanded as `run` expands it: `{{VAR}}`, then a leading
/// `~/`. A relative path is relative to `base`, the directory the node runs
/// in.
pub fn resolve_path(
    value: &str,
    base: &Path,
    home: &Path,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<PathBuf> {
    Ok(base.join(expand_tilde(&expand_vars(value, env)?, home)))
}

/// The directory that contains `file`, which `run` uses as the node's working
/// directory. `file` may be relative.
pub fn config_dir(file: &Path) -> Result<PathBuf> {
    let absolute = std::path::absolute(file)
        .with_context(|| format!("cannot resolve the path {}", file.display()))?;
    Ok(absolute
        .parent()
        .map_or_else(|| PathBuf::from("/"), Path::to_path_buf))
}

/// Create `dir` and its missing parents. When `dir` is in `root`, a missing
/// `root` is created first with mode 0700: it contains the keyfile.
fn create_dir(dir: &Path, root: &Path) -> Result<()> {
    if dir.exists() {
        return Ok(());
    }
    if dir.starts_with(root) && !root.exists() {
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder
            .create(root)
            .with_context(|| format!("cannot create {}", root.display()))?;
    }
    std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))
}

/// The checks and directories `generate-config` needs before it writes:
/// fails when `file` exists, creates the missing directories of `file` and of
/// the keyfile, and returns the keyfile's path when it does not exist yet.
pub fn prepare_generate(
    file: &Path,
    keyfile: &str,
    home: &Path,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<Option<PathBuf>> {
    if file.symlink_metadata().is_ok() {
        bail!("{} exists; it is not overwritten", file.display());
    }
    let dir = config_dir(file)?;
    let keyfile = resolve_path(keyfile, &dir, home, env)
        .with_context(|| format!("in the keyfile path {keyfile}"))?;
    let root = root_dir(home);
    create_dir(&dir, &root)?;
    if let Some(parent) = keyfile.parent() {
        create_dir(parent, &root)?;
    }
    Ok((!keyfile.exists()).then_some(keyfile))
}

/// Write `contents` to `file`, which must not exist.
pub fn write_new(file: &Path, contents: &str) -> Result<()> {
    use std::io::Write;
    let mut handle = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(file)
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::AlreadyExists => {
                anyhow!("{} exists; it is not overwritten", file.display())
            }
            _ => anyhow!("cannot write {}: {e}", file.display()),
        })?;
    handle
        .write_all(contents.as_bytes())
        .with_context(|| format!("cannot write {}", file.display()))
}

/// The command as a shell line, for printing before `run` starts it.
pub fn command_line(binary: &Path, flags: &[String]) -> String {
    let quote = |arg: &str| {
        let plain = !arg.is_empty()
            && arg
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "_@%+=:,./~-".contains(c));
        if plain {
            arg.to_string()
        } else {
            format!("'{}'", arg.replace('\'', r"'\''"))
        }
    };
    std::iter::once(binary.display().to_string())
        .chain(flags.iter().cloned())
        .map(|arg| quote(&arg))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Values `generate-config` writes into the template.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fill {
    pub chain_rpc: String,
    pub keyfile: String,
    pub storage_path: String,
    pub bind_addr: String,
    pub public_multiaddr: Option<String>,
}

impl Fill {
    fn values(&self) -> [(&'static str, Option<&str>); 5] {
        [
            ("chain_rpc", Some(&self.chain_rpc)),
            ("keyfile", Some(&self.keyfile)),
            ("storage_path", Some(&self.storage_path)),
            ("bind_addr", Some(&self.bind_addr)),
            ("public_multiaddr", self.public_multiaddr.as_deref()),
        ]
    }
}

/// The key a template line sets, commented or not: `# key = value` or
/// `key = value`.
fn line_key(line: &str) -> Option<&str> {
    let line = line.strip_prefix("# ").unwrap_or(line);
    let (key, _) = line.split_once(" = ")?;
    let valid = !key.is_empty()
        && key
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    valid.then_some(key)
}

/// The template with the values of `fill` set. Every other key stays as the
/// template has it: commented at the node's default.
pub fn render_toml(fill: &Fill) -> String {
    let mut out = String::with_capacity(TEMPLATE.len());
    for line in TEMPLATE.lines() {
        let value = line_key(line)
            .and_then(|key| fill.values().into_iter().find(|(name, _)| *name == key))
            .and_then(|(name, value)| Some((name, value?)));
        match value {
            Some((name, value)) => out.push_str(&format!(
                "{name} = {}",
                toml::Value::String(value.to_string())
            )),
            None => out.push_str(line),
        }
        out.push('\n');
    }
    out
}

/// The same keys as JSON. JSON has no comments, so it has only the keys the
/// template sets and `public_multiaddr` when given.
pub fn render_json(fill: &Fill) -> Result<String> {
    let mut tables = serde_json::Map::new();
    let mut set = |table: &str, key: &str, value: &str| {
        tables
            .entry(table)
            .or_insert_with(|| Value::Object(Default::default()))
            .as_object_mut()
            .expect("tables are objects")
            .insert(key.to_string(), value.into());
    };
    let template = parse(TEMPLATE, Format::Toml)?;
    for (name, value) in fill.values() {
        let table = template
            .iter()
            .find(|setting| setting.key == name)
            .and_then(|setting| setting.table.as_deref())
            .unwrap_or("http");
        if let Some(value) = value {
            set(table, name, value);
        }
    }
    Ok(serde_json::to_string_pretty(&Value::Object(tables))? + "\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOME: &str = "/home/op";

    fn env(name: &str) -> Option<String> {
        match name {
            "DOMAIN" => Some("provider.example.com".to_string()),
            "RPC_HOST" => Some("rpc.example.org".to_string()),
            _ => None,
        }
    }

    fn flags_of(text: &str) -> Result<NodeConfig> {
        node_config(parse(text, Format::Toml)?, &env, Path::new(HOME))
    }

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    /// A file an operator would write turns into the flags of the same
    /// names: strings and numbers as `--flag=value`, `true` as the bare
    /// flag, `false` as nothing, a list as comma-separated values.
    #[test]
    fn file_becomes_node_flags() {
        let config = flags_of(
            r#"
[settings]
command = "~/bin/storage-provider-node"

[chain]
chain_rpc = "wss://{{RPC_HOST}}:443"
chain_connect_timeout = 60

[identity]
keyfile = "~/.capacity/provider-key.json"

[storage]
storage_path = "~/.capacity/provider-data"

[http]
bind_addr = "0.0.0.0:3333"
public_multiaddr = "/dns4/{{DOMAIN}}/tcp/443/tls/http"
trusted_proxies = ["10.0.0.2", "10.0.0.3"]
cors_allowed_origins = []

[prometheus]
prometheus_external = true
no_prometheus = false
"#,
        )
        .unwrap();
        assert_eq!(
            config.command.as_deref(),
            Some("/home/op/bin/storage-provider-node")
        );
        assert_eq!(
            config.flags,
            strings(&[
                "--chain-rpc=wss://rpc.example.org:443",
                "--chain-connect-timeout=60",
                "--keyfile=/home/op/.capacity/provider-key.json",
                "--storage-path=/home/op/.capacity/provider-data",
                "--bind-addr=0.0.0.0:3333",
                "--public-multiaddr=/dns4/provider.example.com/tcp/443/tls/http",
                "--trusted-proxies=10.0.0.2,10.0.0.3",
                "--prometheus-external",
            ])
        );
    }

    #[test]
    fn json_file_becomes_the_same_flags() {
        let settings = parse(
            r#"{"chain": {"chain_rpc": "ws://127.0.0.1:2222"}, "http": {"trusted_proxies": ["10.0.0.2"]}}"#,
            Format::Json,
        )
        .unwrap();
        let config = node_config(settings, &env, Path::new(HOME)).unwrap();
        assert_eq!(
            config.flags,
            strings(&[
                "--chain-rpc=ws://127.0.0.1:2222",
                "--trusted-proxies=10.0.0.2"
            ])
        );
    }

    /// `{{VAR}}` in a comment is documentation, not a reference; in a value
    /// an unset variable stops `run` and names the variable.
    #[test]
    fn unset_variable_is_rejected_by_name() {
        let ok = flags_of("# {{NOT_USED}}\nchain_rpc = \"ws://x\"\n").unwrap();
        assert_eq!(ok.flags, strings(&["--chain-rpc=ws://x"]));

        let err = flags_of("[chain]\nchain_rpc = \"ws://{{MISSING_HOST}}:2222\"\n")
            .unwrap_err()
            .to_string();
        assert!(err.contains("chain_rpc"), "{err}");
        let chain = format!(
            "{:#}",
            flags_of("[chain]\nchain_rpc = \"ws://{{MISSING_HOST}}\"\n").unwrap_err()
        );
        assert!(chain.contains("`MISSING_HOST` is not set"), "{chain}");
    }

    #[test]
    fn duplicate_key_is_rejected_by_name() {
        for (text, format) in [
            (
                "[chain]\nchain_rpc = \"a\"\nchain_rpc = \"b\"\n",
                Format::Toml,
            ),
            (
                "[chain]\nchain_rpc = \"a\"\n[storage]\nchain_rpc = \"b\"\n",
                Format::Toml,
            ),
            (
                r#"{"chain": {"chain_rpc": "a", "chain_rpc": "b"}}"#,
                Format::Json,
            ),
            (
                r#"{"chain": {"chain_rpc": "a"}, "storage": {"chain_rpc": "b"}}"#,
                Format::Json,
            ),
        ] {
            let err = format!("{:#}", parse(text, format).unwrap_err());
            assert!(err.contains("duplicate key `chain_rpc`"), "{text}: {err}");
        }
    }

    #[test]
    fn invalid_keys_and_values_are_rejected() {
        let err = flags_of("[settings]\ncomand = \"x\"\n")
            .unwrap_err()
            .to_string();
        assert!(err.contains("unknown key `comand`"), "{err}");
        let err = flags_of("ChainRpc = \"x\"\n").unwrap_err().to_string();
        assert!(err.contains("invalid key `ChainRpc`"), "{err}");
        let err = flags_of("[chain.sub]\nx = 1\n").unwrap_err().to_string();
        assert!(err.contains("key `sub`"), "{err}");
    }

    #[test]
    fn tilde_expands_only_as_a_leading_home_reference() {
        let home = Path::new(HOME);
        assert_eq!(expand_tilde("~/a/b", home), "/home/op/a/b");
        assert_eq!(expand_tilde("~", home), "/home/op");
        assert_eq!(expand_tilde("./~/a", home), "./~/a");
        assert_eq!(expand_tilde("~other/a", home), "~other/a");
    }

    #[test]
    fn default_paths_are_in_the_root_directory() {
        let home = Path::new(HOME);
        assert_eq!(root_dir(home), Path::new("/home/op/.capacity"));
        assert_eq!(
            default_config_path(home),
            Path::new("/home/op/.capacity/provider.toml")
        );
        assert_eq!(
            expand_tilde(DEFAULT_KEYFILE, home),
            "/home/op/.capacity/provider-key.json"
        );
        assert_eq!(
            expand_tilde(DEFAULT_STORAGE_PATH, home),
            "/home/op/.capacity/provider-data"
        );
    }

    /// The template is a valid config whose only uncommented keys are the
    /// ones `generate-config` fills, so every substitution has a line to
    /// replace.
    #[test]
    fn template_sets_exactly_the_filled_keys() {
        let settings = parse(TEMPLATE, Format::Toml).unwrap();
        let set: Vec<(&str, &Value)> = settings
            .iter()
            .map(|s| (s.key.as_str(), &s.value))
            .collect();
        assert_eq!(
            set,
            vec![
                ("chain_rpc", &Value::from("ws://127.0.0.1:2222")),
                ("keyfile", &Value::from(DEFAULT_KEYFILE)),
                ("storage_path", &Value::from(DEFAULT_STORAGE_PATH)),
                ("bind_addr", &Value::from(DEFAULT_BIND_ADDR)),
            ]
        );
    }

    fn fill() -> Fill {
        Fill {
            chain_rpc: "wss://rpc.example.org".to_string(),
            keyfile: "~/keys/\"a\".json".to_string(),
            storage_path: "/srv/data".to_string(),
            bind_addr: "127.0.0.1:4000".to_string(),
            public_multiaddr: Some("/dns4/p.example.com/tcp/443/tls/http".to_string()),
        }
    }

    /// The five values land in the file the way `run` reads them; the other
    /// lines (comments and commented keys) are the template's.
    #[test]
    fn rendered_toml_sets_the_given_values() {
        let text = render_toml(&fill());
        let config =
            node_config(parse(&text, Format::Toml).unwrap(), &env, Path::new(HOME)).unwrap();
        assert_eq!(
            config.flags,
            strings(&[
                "--chain-rpc=wss://rpc.example.org",
                "--keyfile=/home/op/keys/\"a\".json",
                "--storage-path=/srv/data",
                "--bind-addr=127.0.0.1:4000",
                "--public-multiaddr=/dns4/p.example.com/tcp/443/tls/http",
            ])
        );
        assert_eq!(text.matches("public_multiaddr").count(), 1, "{text}");
        assert!(text.contains("# trusted_proxies = [\"10.0.0.2\"]"));

        let without = render_toml(&Fill {
            public_multiaddr: None,
            ..fill()
        });
        assert!(without.contains("# public_multiaddr = "), "{without}");
    }

    #[test]
    fn rendered_json_has_the_same_keys() {
        let json = render_json(&fill()).unwrap();
        let config =
            node_config(parse(&json, Format::Json).unwrap(), &env, Path::new(HOME)).unwrap();
        let mut flags = config.flags;
        flags.sort();
        let mut expected = strings(&[
            "--chain-rpc=wss://rpc.example.org",
            "--keyfile=/home/op/keys/\"a\".json",
            "--storage-path=/srv/data",
            "--bind-addr=127.0.0.1:4000",
            "--public-multiaddr=/dns4/p.example.com/tcp/443/tls/http",
        ]);
        expected.sort();
        assert_eq!(flags, expected);
    }

    /// The binary is `command` (a path, relative to the file's directory),
    /// else the name next to storage-cli, else in PATH.
    #[test]
    fn node_binary_is_found_in_the_documented_order() {
        let dir = tempfile::tempdir().unwrap();
        let exe_dir = dir.path().join("exe");
        let path_dir = dir.path().join("path");
        let config_dir = dir.path().join("config");
        for d in [&exe_dir, &path_dir, &config_dir] {
            std::fs::create_dir(d).unwrap();
        }
        let file = format!("{NODE_BINARY}{}", std::env::consts::EXE_SUFFIX);
        let path_var = std::env::join_paths([&path_dir]).unwrap();
        let find = |command| find_node(command, &config_dir, Some(&exe_dir), Some(&path_var));

        assert!(find(None).unwrap_err().to_string().contains("cannot find"));

        std::fs::write(path_dir.join(&file), "").unwrap();
        assert_eq!(find(None).unwrap(), path_dir.join(&file));

        std::fs::write(exe_dir.join(&file), "").unwrap();
        assert_eq!(find(None).unwrap(), exe_dir.join(&file));

        std::fs::create_dir(config_dir.join("bin")).unwrap();
        assert!(find(Some("bin/mynode")).is_err());
        std::fs::write(
            config_dir
                .join("bin")
                .join(format!("mynode{}", std::env::consts::EXE_SUFFIX)),
            "",
        )
        .unwrap();
        assert_eq!(
            find(Some("bin/mynode")).unwrap(),
            config_dir
                .join("bin")
                .join(format!("mynode{}", std::env::consts::EXE_SUFFIX))
        );
    }

    #[test]
    fn printed_command_quotes_what_a_shell_would_split() {
        assert_eq!(
            command_line(
                Path::new("/bin/node"),
                &strings(&["--chain-rpc=ws://a:1", "--keyfile=/my dir/k's.json"])
            ),
            r"/bin/node --chain-rpc=ws://a:1 '--keyfile=/my dir/k'\''s.json'"
        );
    }

    /// `generate-config` creates `~/.capacity` with mode 0700 and reports a
    /// keyfile to create; a second call is rejected and changes nothing.
    #[test]
    fn generate_creates_the_root_privately_and_never_overwrites() {
        let home = tempfile::tempdir().unwrap();
        let file = default_config_path(home.path());

        let keyfile = prepare_generate(&file, DEFAULT_KEYFILE, home.path(), &env).unwrap();
        assert_eq!(
            keyfile,
            Some(root_dir(home.path()).join("provider-key.json"))
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(root_dir(home.path()))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o700, "mode {mode:o}");
        }
        write_new(&file, "first").unwrap();

        let err = prepare_generate(&file, DEFAULT_KEYFILE, home.path(), &env).unwrap_err();
        assert!(err.to_string().contains("exists"), "{err}");
        let err = write_new(&file, "second").unwrap_err();
        assert!(err.to_string().contains("not overwritten"), "{err}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "first");
    }

    /// An existing keyfile is not reported for creation, and a relative
    /// keyfile path is relative to the config file's directory.
    #[test]
    fn generate_keeps_an_existing_keyfile_and_resolves_relative_paths() {
        let home = tempfile::tempdir().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("node").join("provider.toml");
        std::fs::write(dir.path().join("key.json"), "secret").unwrap();

        assert_eq!(
            prepare_generate(&file, "../key.json", home.path(), &env).unwrap(),
            None
        );
        assert!(file.parent().unwrap().is_dir());
        assert!(
            !root_dir(home.path()).exists(),
            "the root is for its own files only"
        );
        assert_eq!(
            prepare_generate(
                &dir.path().join("other.toml"),
                "new.json",
                home.path(),
                &env
            )
            .unwrap(),
            Some(dir.path().join("new.json"))
        );
    }

    /// The keyfile path of `generate-config` expands like the one `run` reads,
    /// so both name the same file; an unset variable stops it before it
    /// creates anything.
    #[test]
    fn generate_expands_variables_in_the_keyfile_path() {
        let home = tempfile::tempdir().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("provider.toml");

        let err = prepare_generate(&file, "{{NO_SUCH_DIR}}/k.json", home.path(), &env).unwrap_err();
        assert!(format!("{err:#}").contains("`NO_SUCH_DIR`"), "{err:#}");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);

        assert_eq!(
            prepare_generate(&file, "{{RPC_HOST}}.json", home.path(), &env).unwrap(),
            Some(dir.path().join("rpc.example.org.json"))
        );
    }

    /// `register`, `update-settings` and `deregister` read four keys, from
    /// any table, expanded like `run` expands them. The unset variable of
    /// another key does not stop them.
    #[test]
    fn cli_defaults_read_the_account_keys() {
        let settings = parse(
            r#"
[chain]
chain_rpc = "wss://{{RPC_HOST}}:443"
relay_chain_spec = "{{NOT_SET}}"

[identity]
keyfile = "~/.capacity/key.json"
key_scheme = "ecdsa"

[http]
public_multiaddr = "/dns4/{{DOMAIN}}/tcp/443"
"#,
            Format::Toml,
        )
        .unwrap();
        let defaults =
            cli_defaults(&settings, Path::new("/etc/node"), Path::new(HOME), &env).unwrap();
        assert_eq!(
            defaults,
            CliDefaults {
                chain_rpc: Some("wss://rpc.example.org:443".to_string()),
                keyfile: Some(PathBuf::from("/home/op/.capacity/key.json")),
                key_scheme: Some("ecdsa".to_string()),
                public_multiaddr: Some("/dns4/provider.example.com/tcp/443".to_string()),
            }
        );
    }

    /// A keyfile path in the file resolves like `run` resolves it: a relative
    /// path against the file's directory, `~/` against the home directory.
    #[test]
    fn cli_defaults_resolve_relative_keyfile_against_the_file() {
        let settings = parse("keyfile = \"keys/p.json\"\n", Format::Toml).unwrap();
        let defaults =
            cli_defaults(&settings, Path::new("/etc/node"), Path::new(HOME), &env).unwrap();
        assert_eq!(
            defaults.keyfile,
            Some(PathBuf::from("/etc/node/keys/p.json"))
        );
        assert_eq!(defaults.chain_rpc, None);
    }

    /// A key the commands read must be a string, and its unset variable
    /// stops them with the key's name.
    #[test]
    fn cli_defaults_reject_bad_values() {
        let read = |text: &str| {
            let settings = parse(text, Format::Toml).unwrap();
            cli_defaults(&settings, Path::new("/"), Path::new(HOME), &env)
                .unwrap_err()
                .to_string()
        };
        assert!(read("chain_rpc = 5\n").contains("chain_rpc"));
        assert!(read("chain_rpc = \"{{NOT_SET}}\"\n").contains("chain_rpc"));
    }
}

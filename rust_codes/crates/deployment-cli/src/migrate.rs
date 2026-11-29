use crate::config::{self, Result, Settings};
use regex::{Captures, Regex};
use std::{collections::BTreeMap, env, fs, io::Write, path::Path};
use tempfile::NamedTempFile;

fn dotenv(source: &str) -> Result<BTreeMap<String, String>> {
    // Dotenv files can contain quoted multiline values and ${NAME:-default} substitutions.
    let binding = Regex::new(r#"(?x)\A[^\S\r\n]*(?:export[^\S\r\n]+)?(?:'([^'\r\n]+)'|([^\s=\x23]+))[^\S\r\n]*=[^\S\r\n]*(?:'((?:\\'|[^'])*)'|"((?:\\"|[^"])*)"|([^\r\n]*))[^\S\r\n]*(?:\x23[^\r\n]*)?(?:\r\n|\n|\r|\z)"#).unwrap();
    let comment = Regex::new(r"\s+#.*$").unwrap();
    let escape = Regex::new(r#"\\([\\'"abfnrtv])"#).unwrap();
    let substitution = Regex::new(r"\$\{([^}:]*)(?::-([^}]*))?\}").unwrap();
    let mut input = source;
    let mut values: BTreeMap<String, String> = BTreeMap::new();
    while !input.trim_start().is_empty() {
        input = input.trim_start();
        if input.starts_with('#') {
            input = input.trim_start_matches(|c| c != '\n' && c != '\r');
            continue;
        }
        let caps = binding.captures(input).ok_or(())?;
        let key = caps.get(1).or_else(|| caps.get(2)).ok_or(())?.as_str();
        if !config::valid_key(key) {
            return Err(());
        }
        let unescaped = if let Some(value) = caps.get(5) {
            comment.replace(value.as_str(), "").trim_end().to_owned()
        } else {
            let single = caps.get(3).is_some();
            let value = caps.get(3).or_else(|| caps.get(4)).ok_or(())?.as_str();
            escape
                .replace_all(value, |c: &Captures| {
                    if single && !matches!(&c[1], "\\" | "'") {
                        return c[0].to_owned();
                    }
                    match &c[1] {
                        "a" => "\x07",
                        "b" => "\x08",
                        "f" => "\x0c",
                        "n" => "\n",
                        "r" => "\r",
                        "t" => "\t",
                        "v" => "\x0b",
                        other => other,
                    }
                    .to_owned()
                })
                .into_owned()
        };
        let expanded = substitution.replace_all(&unescaped, |c: &Captures| {
            values
                .get(&c[1])
                .cloned()
                .or_else(|| env::var(&c[1]).ok())
                .unwrap_or_else(|| c.get(2).map_or("", |v| v.as_str()).to_string())
        });
        if expanded.contains('\0') {
            return Err(());
        }
        values.insert(key.to_string(), expanded.into_owned());
        input = &input[caps.get(0).unwrap().end()..];
    }
    Ok(values)
}

pub fn import(root: &Path, destination: Option<&Path>) -> Result<BTreeMap<String, usize>> {
    let mut sections = Settings::new();
    for (section, file) in [
        ("sdk", ".env"),
        ("webui", ".env.openwebui"),
        ("litellm", "examples/litellm/.env"),
        ("ai_usage", ".env.ai_usage"),
        ("company_ai_access", "examples/company_ai_access/.env"),
    ] {
        let path = root.join(file);
        if !path.is_file() {
            continue;
        }
        let mut values = dotenv(&fs::read_to_string(path).map_err(|_| ())?)?;
        if section == "litellm" {
            for (old, new) in [
                ("GEMMA4_API_BASE", "LOCAL_MODEL_API_BASE"),
                ("GEMMA4_API_KEY", "LOCAL_MODEL_API_KEY"),
                ("GEMMA4_DEV_API_BASE", "LOCAL_MODEL_DEV_API_BASE"),
            ] {
                if let Some(v) = values.remove(old) {
                    if values.get(new).is_some_and(|existing| existing != &v) {
                        return Err(());
                    }
                    values.insert(new.into(), v);
                }
            }
        }
        sections.insert(section.to_string(), values);
    }
    if sections.is_empty() {
        return Err(());
    }
    let default_path = root.join("config.local.toml");
    let path = destination.unwrap_or(&default_path);
    let parent = path
        .parent()
        .filter(|s| !s.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut temp = NamedTempFile::new_in(parent).map_err(|_| ())?;
    let text = toml::to_string(&sections).map_err(|_| ())?;
    temp.write_all(text.as_bytes())
        .and_then(|()| temp.as_file().sync_all())
        .map_err(|_| ())?;
    if config::read(temp.path())? != sections {
        return Err(());
    }
    temp.persist_noclobber(path).map_err(|_| ())?;
    Ok(sections.into_iter().map(|(s, v)| (s, v.len())).collect())
}

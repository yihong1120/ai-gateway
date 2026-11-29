use std::{
    collections::BTreeMap,
    env, fs,
    path::{Path, PathBuf},
};
use toml::Value;

pub type Settings = BTreeMap<String, BTreeMap<String, String>>;
pub type Result<T> = std::result::Result<T, ()>;

pub fn valid_key(key: &str) -> bool {
    key.starts_with(|c: char| c.is_ascii_uppercase())
        && key
            .bytes()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
}

pub fn file_path(explicit: Option<&Path>) -> Result<PathBuf> {
    let mut path = explicit
        .map(Path::to_path_buf)
        .or_else(|| env::var_os("AI_GATEWAY_CONFIG").map(PathBuf::from))
        .unwrap_or_else(|| "config.local.toml".into());
    if let Ok(rest) = path.strip_prefix("~") {
        path = PathBuf::from(env::var_os("HOME").ok_or(())?).join(rest);
    }
    std::path::absolute(path).map_err(|_| ())
}

pub fn read(path: &Path) -> Result<Settings> {
    let source = fs::read_to_string(path).map_err(|_| ())?;
    let table = source.parse::<toml::Table>().map_err(|_| ())?;
    let mut document = Settings::new();
    for (section, values) in table {
        let mut settings = BTreeMap::new();
        for (key, value) in values.as_table().ok_or(())? {
            if !valid_key(key) {
                return Err(());
            }
            let text = match value {
                Value::String(s) if !s.contains('\0') => s.clone(),
                Value::Integer(i) => i.to_string(),
                Value::Float(f) if f.is_finite() => {
                    let value = format!("{f:?}");
                    if let Some((mantissa, exponent)) = value.split_once('e') {
                        let exponent = exponent.parse::<i32>().map_err(|_| ())?;
                        format!("{mantissa}e{exponent:+03}")
                    } else {
                        value
                    }
                }
                Value::Boolean(b) => b.to_string(),
                _ => return Err(()),
            };
            settings.insert(key.clone(), text);
        }
        document.insert(section, settings);
    }
    Ok(document)
}

pub fn environment(section: &str, explicit: Option<&Path>) -> Result<BTreeMap<String, String>> {
    let path = file_path(explicit)?;
    let mut values = if path.is_file() {
        let mut section = read(&path)?.remove(section).ok_or(())?;
        section.retain(|k, _| env::var_os(k).is_none());
        section.insert(
            "AI_GATEWAY_CONFIG".into(),
            fs::canonicalize(path)
                .map_err(|_| ())?
                .to_str()
                .ok_or(())?
                .into(),
        );
        section
    } else if explicit.is_some() || env::var_os("AI_GATEWAY_CONFIG").is_some() {
        return Err(());
    } else {
        BTreeMap::new()
    };
    values.insert("PYTHON_DOTENV_DISABLED".into(), "1".into());
    Ok(values)
}

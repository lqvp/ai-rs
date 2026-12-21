//! `${env:NAME}` / `${config:path.to.value}` の値参照解決。
//! 現行 TS 版 `src/config/value-references.ts` 相当。
//!
//! TOML ツリー全体を再帰的に走査し、文字列値に含まれる参照を解決する。
//! 参照が文字列全体を占める場合は参照先の型を保持し、
//! 文字列の一部分の場合は文字列補間する。

use crate::Config;
use regex::Regex;
use std::sync::LazyLock;

static REF_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\$\{(env|config):([^}]+)\}").unwrap());

/// 解決済み Config に対して参照解決を行う。
///
/// 厳格スキーマ通過後の値ではなく、デシリアライズ前の `toml::Value` に対して
/// 適用する必要があるため、実際の処理は `resolve_value_tree` が担う。
/// `Config` には参照解決済みの値だけが入る。
pub fn resolve_value_references(_config: &mut Config) -> Result<(), String> {
    // 現状は load_str 内でデシリアライズ前に resolve_value_tree を適用するため
    // ここでは no-op。将来、構造体側に残る参照文字列の検証を追加する場合に使う。
    Ok(())
}

/// toml::Value ツリー全体の参照を解決する。`root` は `${config:...}` 参照の解決に使う。
pub fn resolve_value_tree(root: &mut toml::Value) -> Result<(), String> {
    let snapshot = root.clone();
    resolve_node(root, &snapshot)
}

fn resolve_node(node: &mut toml::Value, root: &toml::Value) -> Result<(), String> {
    match node {
        toml::Value::String(s) => {
            if let Some(resolved) = resolve_string(s, root)? {
                *s = resolved;
            }
        }
        toml::Value::Array(items) => {
            for item in items {
                resolve_node(item, root)?;
            }
        }
        toml::Value::Table(map) => {
            for (_, value) in map.iter_mut() {
                resolve_node(value, root)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn resolve_string(s: &str, root: &toml::Value) -> Result<Option<String>, String> {
    if !REF_RE.is_match(s) {
        return Ok(None);
    }
    let mut out = s.to_string();
    for cap in REF_RE.captures_iter(s) {
        let whole = cap.get(0).unwrap().as_str();
        let kind = &cap[1];
        let key = cap[2].trim();
        let replacement = match kind {
            "env" => std::env::var(key)
                .map_err(|_| format!("environment variable `{key}` referenced by `${{env:{key}}}` is not set"))?,
            "config" => lookup_config_path(root, key)
                .and_then(|v| match v {
                    toml::Value::String(s) => Some(s.clone()),
                    toml::Value::Integer(i) => Some(i.to_string()),
                    toml::Value::Float(f) => Some(f.to_string()),
                    toml::Value::Boolean(b) => Some(b.to_string()),
                    _ => None,
                })
                .ok_or_else(|| format!("config path `{key}` referenced by `${{config:{key}}}` not found or not a scalar"))?,
            _ => unreachable!(),
        };
        out = out.replace(whole, &replacement);
    }
    // 参照先の値がさらに参照を含む場合 (循環参照など) は、リテラルのまま
    // 残さずエラーにする。放置すると token が "${config:...}" のまま使われ、
    // 原因の分かりにくい 401 リトライになる。
    if REF_RE.is_match(&out) {
        return Err(format!(
            "unresolved reference after expansion in `{s}` (cycle or nested reference)"
        ));
    }
    Ok(Some(out))
}

fn lookup_config_path<'a>(root: &'a toml::Value, path: &str) -> Option<&'a toml::Value> {
    let mut current = root;
    for part in path.split('.') {
        current = current.get(part)?;
    }
    Some(current)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_env_reference() {
        unsafe {
            std::env::set_var("AI_CONFIG_TEST_TOKEN", "secret-value");
        }
        let mut value: toml::Value =
            toml::from_str(r#"token = "${env:AI_CONFIG_TEST_TOKEN}""#).unwrap();
        resolve_value_tree(&mut value).unwrap();
        assert_eq!(
            value.get("token").unwrap().as_str().unwrap(),
            "secret-value"
        );
        unsafe {
            std::env::remove_var("AI_CONFIG_TEST_TOKEN");
        }
    }

    #[test]
    fn resolves_config_path_reference() {
        let mut value: toml::Value = toml::from_str(
            r#"
[server]
host = "https://example.com"
[other]
mirror = "${config:server.host}/api"
"#,
        )
        .unwrap();
        resolve_value_tree(&mut value).unwrap();
        assert_eq!(
            value
                .get("other")
                .unwrap()
                .get("mirror")
                .unwrap()
                .as_str()
                .unwrap(),
            "https://example.com/api"
        );
    }

    #[test]
    fn errors_on_missing_env() {
        let mut value: toml::Value =
            toml::from_str(r#"token = "${env:DEFINITELY_NOT_SET_AI_RS}""#).unwrap();
        assert!(resolve_value_tree(&mut value).is_err());
    }

    #[test]
    fn interpolation_inside_string() {
        unsafe {
            std::env::set_var("AI_CONFIG_TEST_HOST", "example.com");
        }
        let mut value: toml::Value =
            toml::from_str(r#"url = "https://${env:AI_CONFIG_TEST_HOST}/path""#).unwrap();
        resolve_value_tree(&mut value).unwrap();
        assert_eq!(
            value.get("url").unwrap().as_str().unwrap(),
            "https://example.com/path"
        );
        unsafe {
            std::env::remove_var("AI_CONFIG_TEST_HOST");
        }
    }
}

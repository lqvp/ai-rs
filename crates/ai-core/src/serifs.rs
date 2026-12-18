//! serifs: せりふ管理。設計書 §14.1 #4 — 外部 TOML オーバーライドを維持。
//!
//! デフォルトは埋め込み TOML (`include_str!`)、外部 TOML があればキー単位でマージ。
//! TS 版の `serifs.ts` はネストした関数群だが、Rust 版はフラットなキー空間
//! (例: `core.yesOrNo`) のテンプレート文字列として管理する。

use std::collections::HashMap;
use std::path::Path;

const DEFAULT_SERIFS: &str = include_str!("../default_serifs.toml");

#[derive(Clone)]
pub struct Serifs {
    entries: HashMap<String, String>,
}

impl Serifs {
    pub fn load(memory_dir: &str) -> Self {
        let mut entries = Self::parse(DEFAULT_SERIFS).unwrap_or_default();

        // 外部オーバーライド: memory_dir/serifs.toml があればキー単位でマージ
        let override_path = Path::new(memory_dir).join("serifs.toml");
        if let Ok(raw) = std::fs::read_to_string(&override_path) {
            if let Some(overrides) = Self::parse(&raw) {
                for (key, value) in overrides {
                    entries.insert(key, value);
                }
                tracing::info!(path = %override_path.display(), "loaded serif overrides");
            }
        }
        Self { entries }
    }

    fn parse(raw: &str) -> Option<HashMap<String, String>> {
        let value: toml::Value = toml::from_str(raw).ok()?;
        let mut out = HashMap::new();
        flatten(&value, "", &mut out);
        Some(out)
    }

    /// キーでせりふを取得。`vars` は `{name}` 形式のプレースホルダ置換。
    /// キーが無い場合はキー自体を返す (文言欠落を黙らせない)。
    pub fn get(&self, key: &str, vars: &[(&str, &str)]) -> String {
        let template = match self.entries.get(key) {
            Some(t) => t.clone(),
            None => {
                tracing::warn!(key, "serif key not found");
                return format!("[{key}]");
            }
        };
        let mut out = template;
        for (name, value) in vars {
            out = out.replace(&format!("{{{name}}}"), value);
        }
        out
    }
}

fn flatten(value: &toml::Value, prefix: &str, out: &mut HashMap<String, String>) {
    if let toml::Value::Table(map) = value {
        for (key, child) in map {
            let path = if prefix.is_empty() {
                key.clone()
            } else {
                format!("{prefix}.{key}")
            };
            match child {
                toml::Value::String(s) => {
                    out.insert(path, s.clone());
                }
                toml::Value::Array(items) => {
                    // 配列は改行区切りのバリエーションとして保持 (ランダム選択は呼び出し側)
                    let joined = items
                        .iter()
                        .filter_map(|i| i.as_str())
                        .collect::<Vec<_>>()
                        .join("\n---\n");
                    out.insert(path, joined);
                }
                other => flatten(other, &path, out),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_interpolates() {
        let serifs = Serifs::load("/nonexistent-dir-for-test");
        let text = serifs.get("core.yesOrNo", &[]);
        assert!(!text.starts_with("[core.yesOrNo]"));
    }

    #[test]
    fn missing_key_returns_key_marker() {
        let serifs = Serifs::load("/nonexistent-dir-for-test");
        assert_eq!(serifs.get("no.such.key", &[]), "[no.such.key]");
    }
}

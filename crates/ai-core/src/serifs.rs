//! serifs: せりふ管理。設計書 §14.1 #4 — 外部 TOML オーバーライドを維持。
//!
//! デフォルトは埋め込み TOML (`include_str!`)、外部 TOML があればキー単位でマージ。
//! TS 版の `serifs.ts` はネストした関数群だが、Rust 版はフラットなキー空間
//! (例: `core.yesOrNo`) のテンプレート文字列として管理する。
//! 配列はバリエーション群として保持し、`get_array` でランダム選択する。

use std::collections::HashMap;
use std::path::Path;

const DEFAULT_SERIFS: &str = include_str!("../default_serifs.toml");

#[derive(Clone)]
pub struct Serifs {
    entries: HashMap<String, String>,
    arrays: HashMap<String, Vec<String>>,
}

impl Serifs {
    pub fn load(memory_dir: &str) -> Self {
        let (mut entries, mut arrays) = Self::parse(DEFAULT_SERIFS);

        // 外部オーバーライド: memory_dir/serifs.toml があればキー単位でマージ
        let override_path = Path::new(memory_dir).join("serifs.toml");
        if let Ok(raw) = std::fs::read_to_string(&override_path) {
            let (oe, oa) = Self::parse(&raw);
            for (key, value) in oe {
                entries.insert(key, value);
            }
            for (key, value) in oa {
                arrays.insert(key, value);
            }
            tracing::info!(path = %override_path.display(), "loaded serif overrides");
        }
        Self { entries, arrays }
    }

    fn parse(raw: &str) -> (HashMap<String, String>, HashMap<String, Vec<String>>) {
        let value: toml::Value = match toml::from_str(raw) {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(error = %e, "failed to parse serifs toml");
                return (HashMap::new(), HashMap::new());
            }
        };
        let mut entries = HashMap::new();
        let mut arrays = HashMap::new();
        flatten(&value, "", &mut entries, &mut arrays);
        (entries, arrays)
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

    pub fn array_len(&self, key: &str) -> Option<usize> {
        self.arrays.get(key).map(|l| l.len())
    }

    pub fn array_get(&self, key: &str, index: usize) -> Option<String> {
        self.arrays.get(key)?.get(index).cloned()
    }

    /// 配列せりふからランダムに 1 件選ぶ (TS 版の配列ランダム選択相当)。
    pub fn get_random(&self, key: &str) -> Option<String> {
        use rand::RngExt;
        let list = self.arrays.get(key)?;
        if list.is_empty() {
            return None;
        }
        let mut rng = rand::rng();
        Some(list[rng.random_range(0..list.len())].clone())
    }
}

fn flatten(
    value: &toml::Value,
    prefix: &str,
    out: &mut HashMap<String, String>,
    arrays: &mut HashMap<String, Vec<String>>,
) {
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
                    let list: Vec<String> = items
                        .iter()
                        .filter_map(|i| i.as_str().map(|s| s.to_string()))
                        .collect();
                    arrays.insert(path, list);
                }
                other => flatten(other, &path, out, arrays),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_key_exists() {
        let serifs = Serifs::load("/nonexistent-dir");
        assert_eq!(serifs.get("ping.pong", &[]), "PONG!");
    }

    #[test]
    fn missing_key_returns_marker() {
        let serifs = Serifs::load("/nonexistent-dir");
        assert_eq!(serifs.get("no.such.key", &[]), "[no.such.key]");
    }

    #[test]
    fn random_array_pick() {
        let serifs = Serifs::load("/nonexistent-dir");
        let pick = serifs.get_random("noting.notes");
        assert!(pick.is_some());
    }
}

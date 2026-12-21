//! emoji-catalog.ts の移植。カスタム絵文字カタログ。
//! コンテキスト連想パレット選択・validateReaction まで TS parity。

use super::json_file_store::JsonFileStore;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmojiCatalogItem {
    pub name: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    pub category: Option<String>,
    #[serde(rename = "localOnly", default)]
    pub local_only: bool,
    #[serde(rename = "isSensitive", default)]
    pub is_sensitive: bool,
    #[serde(rename = "roleIdsThatCanBeUsedThisEmojiAsReaction", default)]
    pub role_ids: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct EmojiCacheFile {
    #[serde(rename = "fetchedAt")]
    fetched_at: i64,
    #[serde(default)]
    emojis: Vec<EmojiCatalogItem>,
}

fn default_cache() -> EmojiCacheFile {
    EmojiCacheFile {
        fetched_at: 0,
        emojis: Vec::new(),
    }
}

fn custom_emoji_name_re() -> regex::Regex {
    regex::Regex::new(r"^[a-zA-Z0-9_+-]+$").unwrap()
}

fn normalize_cache_file(raw: serde_json::Value) -> EmojiCacheFile {
    let fetched_at = raw
        .get("fetchedAt")
        .and_then(serde_json::Value::as_i64)
        .unwrap_or(0);
    let emojis = raw
        .get("emojis")
        .and_then(|e| e.as_array())
        .map_or_default(|arr| {
            arr.iter()
                .filter_map(|e| {
                    let name = e.get("name").and_then(|n| n.as_str())?;
                    if name.trim().is_empty() || !custom_emoji_name_re().is_match(name) {
                        return None;
                    }
                    Some(EmojiCatalogItem {
                        name: name.to_string(),
                        aliases: e.get("aliases").and_then(|a| a.as_array()).map_or_default(
                            |arr| {
                                arr.iter()
                                    .filter_map(|a| {
                                        a.as_str().map(std::string::ToString::to_string)
                                    })
                                    .collect()
                            },
                        ),
                        category: e
                            .get("category")
                            .and_then(|c| c.as_str())
                            .map(std::string::ToString::to_string),
                        local_only: e
                            .get("localOnly")
                            .and_then(serde_json::Value::as_bool)
                            .unwrap_or(false),
                        is_sensitive: e
                            .get("isSensitive")
                            .and_then(serde_json::Value::as_bool)
                            .unwrap_or(false),
                        role_ids: e
                            .get("roleIdsThatCanBeUsedThisEmojiAsReaction")
                            .and_then(|r| r.as_array())
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(|r| {
                                        r.as_str().map(std::string::ToString::to_string)
                                    })
                                    .collect()
                            }),
                    })
                })
                .collect()
        });
    EmojiCacheFile { fetched_at, emojis }
}

fn nsfw_re() -> regex::Regex {
    regex::Regex::new(r"(?i)えち|nsfw|r-?18|エロ|性的|porn|hentai").unwrap()
}

/// コンテキスト→連想ステム (TS CONTEXT_STEMS parity)
fn context_stems() -> Vec<(regex::Regex, Vec<&'static str>)> {
    vec![
        (
            regex::Regex::new(r"(?i)ありがと|感謝|助か|たすか|礼").unwrap(),
            vec!["arigato", "thank", "kansha", "heart"],
        ),
        (
            regex::Regex::new(r"(?i)おはよ|朝").unwrap(),
            vec!["ohayo", "morning", "sun"],
        ),
        (
            regex::Regex::new(r"(?i)おやすみ|寝|眠|ねむ").unwrap(),
            vec!["oyasumi", "sleep", "nemui", "zzz", "futon"],
        ),
        (
            regex::Regex::new(r"(?i)草|笑|わろ|ｗ|w{2,}").unwrap(),
            vec!["kusa", "wara", "lol", "smile", "niyari"],
        ),
        (
            regex::Regex::new(r"(?i)飯|ご飯|ごはん|食べ|美味|うま|ランチ|夕飯|朝飯").unwrap(),
            vec![
                "meshi", "food", "oishii", "gohan", "yummy", "ramen", "curry",
            ],
        ),
        (
            regex::Regex::new(r"(?i)おめでと|祝|誕生日|合格|記念").unwrap(),
            vec!["omedeto", "congrats", "iwai", "party", "クラッカー"],
        ),
        (
            regex::Regex::new(r"(?i)疲|つかれ|しんど|仕事|残業|無理").unwrap(),
            vec!["otsukare", "pien", "iyashi", "coffee", "care"],
        ),
        (
            regex::Regex::new(r"(?i)猫|ねこ|にゃ|ぬこ").unwrap(),
            vec!["neko", "cat", "nyan", "nya"],
        ),
        (
            regex::Regex::new(r"(?i)犬|いぬ|わん").unwrap(),
            vec!["inu", "dog", "wan"],
        ),
        (
            regex::Regex::new(r"(?i)可愛|かわい|尊|すき|好き|推").unwrap(),
            vec!["kawaii", "cute", "love", "suki", "heart", "toutoi"],
        ),
        (
            regex::Regex::new(r"(?i)すご|凄|神|えら|偉|天才|最高").unwrap(),
            vec!["sugoi", "kami", "erai", "star", "sparkle", "saikou"],
        ),
        (
            regex::Regex::new(r"(?i)応援|頑張|がんば|ファイト").unwrap(),
            vec!["ouen", "ganba", "fight", "yoshi"],
        ),
        (
            regex::Regex::new(r"(?i)驚|えっ|まじ|マジ|びっくり").unwrap(),
            vec!["ee", "bikkuri", "surprise", "shock"],
        ),
        (
            regex::Regex::new(r"(?i)悲|泣|つら|ぴえん").unwrap(),
            vec!["cry", "sad", "pien", "yoshiyoshi"],
        ),
        (
            regex::Regex::new(r"(?i)お茶|コーヒー|紅茶|酒|飲").unwrap(),
            vec!["tea", "coffee", "drink", "kanpai"],
        ),
        (
            regex::Regex::new(r"(?i)おつかれ|お疲れ").unwrap(),
            vec!["otsukare", "otsu"],
        ),
        (
            regex::Regex::new(r"(?i)わか|理解|なるほど").unwrap(),
            vec!["wakaru", "naruhodo", "sorena", "nod"],
        ),
        (
            regex::Regex::new(r"(?i)よし|やるぞ").unwrap(),
            vec!["yoshi", "ok", "good"],
        ),
    ]
}

const STAPLE_HINTS: [&str; 23] = [
    "like", "love", "heart", "good", "nice", "smile", "happy", "laugh", "nod", "wai", "yoshi",
    "naruhodo", "wakaru", "otsukare", "kawaii", "sugoi", "arigato", "kusa", "ok", "clap", "star",
    "sparkle", "iine",
];

fn sample_shuffled<T: Clone>(items: &[T], count: usize) -> Vec<T> {
    use rand::seq::SliceRandom;
    let mut rng = rand::rng();
    let mut indices: Vec<usize> = (0..items.len()).collect();
    indices.shuffle(&mut rng);
    indices
        .iter()
        .take(count)
        .map(|&i| items[i].clone())
        .collect()
}

#[derive(Clone)]
pub struct EmojiCatalog {
    store: Arc<JsonFileStore<EmojiCacheFile>>,
    cache_ttl_ms: i64,
    nsfw_categories_lower: Vec<String>,
    api: Option<ai_misskey::ApiClient>,
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

impl EmojiCatalog {
    pub fn new(
        cache_file_path: PathBuf,
        cache_ttl_hours: i64,
        nsfw_categories: Vec<String>,
    ) -> Self {
        Self {
            store: Arc::new(JsonFileStore::new(
                cache_file_path,
                default_cache,
                normalize_cache_file,
                false,
            )),
            cache_ttl_ms: cache_ttl_hours * 3_600_000,
            nsfw_categories_lower: nsfw_categories.iter().map(|c| c.to_lowercase()).collect(),
            api: None,
        }
    }

    /// API クライアントを接続 (TS fetchEmojis parity — TTL 切れ時にサーバーから再取得)
    #[must_use]
    pub fn with_api(mut self, api: ai_misskey::ApiClient) -> Self {
        self.api = Some(api);
        self
    }

    pub async fn cached_emojis(&self) -> Vec<EmojiCatalogItem> {
        self.store.load().await.map_or_default(|f| f.emojis)
    }

    pub async fn needs_refresh(&self) -> bool {
        let cache = self.store.load().await.unwrap_or_else(|_| default_cache());
        now_ms() - cache.fetched_at >= self.cache_ttl_ms
    }

    pub async fn store_emojis(&self, emojis: Vec<EmojiCatalogItem>) {
        let _ = self
            .store
            .update(|file| {
                file.emojis = emojis.clone();
                file.fetched_at = now_ms();
                ((), true)
            })
            .await;
    }

    fn is_safe_item(&self, item: &EmojiCatalogItem) -> bool {
        if item.is_sensitive {
            return false;
        }
        if let Some(category) = &item.category {
            let lower = category.to_lowercase();
            if self.nsfw_categories_lower.contains(&lower) {
                return false;
            }
            if nsfw_re().is_match(category) {
                return false;
            }
        }
        if nsfw_re().is_match(&item.name) {
            return false;
        }
        // role限定絵文字は使えない (TS parity)
        if let Some(role_ids) = &item.role_ids {
            if !role_ids.is_empty() {
                return false;
            }
        }
        true
    }

    /// 安全な絵文字 (TS getSafeEmojis parity) —
    /// キャッシュが新鮮ならそれを使い、TTL 切れなら API から再取得して保存する。
    /// 取得失敗時は期限切れキャッシュへフォールバックする
    pub async fn get_safe_emojis(&self) -> Vec<EmojiCatalogItem> {
        let cache = self.store.load().await.unwrap_or_else(|_| default_cache());
        let fresh = !cache.emojis.is_empty() && now_ms() - cache.fetched_at < self.cache_ttl_ms;
        if fresh {
            return cache
                .emojis
                .iter()
                .filter(|e| self.is_safe_item(e))
                .cloned()
                .collect();
        }

        if let Some(api) = &self.api {
            let fetched = api
                .api::<serde_json::Value>("emojis", &serde_json::json!({}), true)
                .await;
            match fetched {
                Ok(res) => {
                    let items: Vec<EmojiCatalogItem> = res
                        .get("emojis")
                        .and_then(|e| e.as_array())
                        .map_or_default(|arr| {
                            arr.iter()
                                .filter_map(|e| serde_json::from_value(e.clone()).ok())
                                .collect()
                        });
                    let safe: Vec<EmojiCatalogItem> =
                        items.into_iter().filter(|e| self.is_safe_item(e)).collect();
                    self.store_emojis(safe.clone()).await;
                    return safe;
                }
                Err(e) => {
                    tracing::warn!(error = %e, "カスタム絵文字一覧の取得に失敗しました");
                }
            }
        }
        // フォールバック — 期限切れでもキャッシュがあれば使う (TS parity)
        cache
            .emojis
            .iter()
            .filter(|e| self.is_safe_item(e))
            .cloned()
            .collect()
    }

    /// コンテキスト連想パレット選択 (TS selectPalette parity)
    pub async fn select_palette(
        &self,
        context_text: &str,
        is_remote_note: bool,
        recent_emojis: &[String],
        max_count: usize,
    ) -> Vec<String> {
        let all_safe = self.get_safe_emojis().await;
        let pool: Vec<&EmojiCatalogItem> = if is_remote_note {
            all_safe.iter().filter(|e| !e.local_only).collect()
        } else {
            all_safe.iter().collect()
        };
        if pool.is_empty() {
            return Vec::new();
        }

        let recent_set: std::collections::HashSet<String> =
            recent_emojis.iter().map(|e| e.to_lowercase()).collect();
        let mut chosen: Vec<&EmojiCatalogItem> = Vec::new();
        let mut chosen_names = std::collections::HashSet::new();

        macro_rules! add_item {
            ($item:expr) => {
                if chosen.len() < max_count {
                    let lower = $item.name.to_lowercase();
                    if !chosen_names.contains(&lower) {
                        chosen_names.insert(lower);
                        chosen.push($item);
                    }
                }
            };
        }

        // テキスト中の :name: を直接拾う (TS parity)
        let re_name = regex::Regex::new(r":([a-zA-Z0-9_+-]+):").unwrap();
        for caps in re_name.captures_iter(context_text) {
            let name = caps[1].to_lowercase();
            if let Some(found) = pool.iter().find(|e| e.name.to_lowercase() == name) {
                add_item!(*found);
            }
        }

        // コンテキスト連想 (TS parity)
        let mut hints = std::collections::HashSet::new();
        for (pattern, stems) in context_stems() {
            if pattern.is_match(context_text) {
                for stem in stems {
                    hints.insert(stem.to_lowercase());
                }
            }
        }
        if !hints.is_empty() {
            let matched: Vec<&EmojiCatalogItem> = pool
                .iter()
                .filter(|e| {
                    let hay = format!(
                        "{} {} {}",
                        e.name,
                        e.category.clone().unwrap_or_default(),
                        e.aliases.join(" ")
                    )
                    .to_lowercase();
                    hints.iter().any(|hint: &String| hay.contains(hint))
                })
                .copied()
                .collect();
            for item in sample_shuffled(&matched, 12) {
                add_item!(item);
            }
        }

        // 定番の補充 (TS parity)
        let non_recent_pool: Vec<&EmojiCatalogItem> = pool
            .iter()
            .filter(|e| !recent_set.contains(&format!(":{}:", e.name.to_lowercase())))
            .copied()
            .collect();
        let staples: Vec<&EmojiCatalogItem> = non_recent_pool
            .iter()
            .filter(|e| {
                let hay = format!("{} {}", e.name, e.aliases.join(" ")).to_lowercase();
                STAPLE_HINTS.iter().any(|hint| hay.contains(hint))
            })
            .copied()
            .collect();
        for item in sample_shuffled(&staples, 8) {
            add_item!(item);
        }

        // 残りをランダムに埋める (TS parity)
        if chosen.len() < max_count {
            let remaining: Vec<&EmojiCatalogItem> = non_recent_pool
                .iter()
                .filter(|e| !chosen_names.contains(&e.name.to_lowercase()))
                .copied()
                .collect();
            for item in sample_shuffled(&remaining, max_count - chosen.len()) {
                add_item!(item);
            }
        }

        chosen.iter().map(|e| format!(":{}:", e.name)).collect()
    }

    /// リアクション文字列の検証 (TS validateReaction parity)
    pub async fn validate_reaction(
        &self,
        raw: Option<&str>,
        is_remote_note: bool,
        fallback: Option<&str>,
    ) -> Option<String> {
        let raw = raw?;
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
            return None;
        }

        let fallback_string = fallback.map(std::string::ToString::to_string);

        if trimmed.starts_with(':') && trimmed.ends_with(':') && trimmed.len() >= 3 {
            let name = trimmed[1..trimmed.len() - 1].trim();
            if !custom_emoji_name_re().is_match(name) {
                return fallback_string;
            }
            let safe = self.get_safe_emojis().await;
            let lower = name.to_lowercase();
            if let Some(exact) = safe.iter().find(|e| e.name.to_lowercase() == lower) {
                if is_remote_note && exact.local_only {
                    return fallback_string;
                }
                return Some(format!(":{}:", exact.name));
            }
            if let Some(by_alias) = safe
                .iter()
                .find(|e| e.aliases.iter().any(|a| a.to_lowercase() == lower))
            {
                if !is_remote_note || !by_alias.local_only {
                    return Some(format!(":{}:", by_alias.name));
                }
            }
            return fallback_string;
        }

        // unicode 絵文字1つならそのまま (TS twemoji parity — emojis クレートで判定)
        if emojis::get(trimmed).is_some() {
            return Some(trimmed.to_string());
        }

        fallback_string
    }
}

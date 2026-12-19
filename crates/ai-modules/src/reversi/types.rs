//! reversi の対局データ型。TS 版 types.ts の移植。

use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
pub struct ReversiUser {
    pub id: String,
    pub username: String,
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ReversiGame {
    pub id: String,
    #[serde(rename = "user1Id")]
    pub user1_id: String,
    #[serde(rename = "user2Id")]
    pub user2_id: String,
    pub user1: ReversiUser,
    pub user2: ReversiUser,
    /// 黒番 (1: user1, 2: user2)
    #[serde(default)]
    pub black: Option<i64>,
    pub map: Vec<String>,
    #[serde(rename = "isLlotheo", default)]
    pub is_llotheo: bool,
    #[serde(rename = "canPutEverywhere", default)]
    pub can_put_everywhere: bool,
    #[serde(rename = "loopedBoard", default)]
    pub looped_board: bool,
    #[serde(default)]
    pub surrendered: bool,
}

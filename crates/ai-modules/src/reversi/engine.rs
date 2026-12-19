//! reversi エンジン。TS 版 `src/modules/reversi/engine.ts` の移植。
//! カスタムマップ・ループ盤・ロセオ (isLlotheo)・どこでも置けるモード対応。

/// true = 黒, false = 白 (TS parity)
pub type Color = bool;
pub const BLACK: Color = true;
pub const WHITE: Color = false;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MapCell {
    Null,
    Empty,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Options {
    pub is_llotheo: bool,
    pub can_put_everywhere: bool,
    pub looped_board: bool,
}

#[derive(Debug, Clone)]
pub struct Undo {
    pub color: Color,
    pub pos: usize,
    pub effects: Vec<usize>,
    pub turn: Option<Color>,
}

pub struct Game {
    pub map: Vec<MapCell>,
    pub map_width: usize,
    pub map_height: usize,
    /// 石の状態: Some(color) = 石あり, None = 空き
    pub board: Vec<Option<Color>>,
    /// 配置可能マスか (TS の map[] != 'null' 相当)
    pub playable: Vec<bool>,
    pub opts: Options,
    pub turn: Option<Color>,
    pub prev_pos: i64,
    pub prev_color: Option<Color>,
    logs: Vec<Undo>,
}

impl Game {
    pub fn new(map: &[String], opts: Options) -> Self {
        let map_width = map[0].chars().count();
        let map_height = map.len();
        let map_data: String = map.join("");

        let board: Vec<Option<Color>> = map_data
            .chars()
            .map(|d| match d {
                'b' => Some(BLACK),
                'w' => Some(WHITE),
                _ => None,
            })
            .collect();

        let mut map_cells = Vec::new();
        let mut playable = Vec::new();
        for d in map_data.chars() {
            match d {
                '-' | 'b' | 'w' => {
                    map_cells.push(MapCell::Empty);
                    playable.push(true);
                }
                _ => {
                    map_cells.push(MapCell::Null);
                    playable.push(false);
                }
            }
        }

        let mut game = Self {
            map: map_cells,
            map_width,
            map_height,
            board,
            playable,
            opts,
            turn: Some(BLACK),
            prev_pos: -1,
            prev_color: None,
            logs: Vec::new(),
        };

        // 開始時点で片方しか打てない/勝敗が決しているマップ対応 (TS parity)
        if !game.can_put_somewhere(BLACK) {
            game.turn = if game.can_put_somewhere(WHITE) {
                Some(WHITE)
            } else {
                None
            };
        }
        game
    }

    pub fn black_count(&self) -> usize {
        self.board.iter().filter(|x| **x == Some(BLACK)).count()
    }

    pub fn white_count(&self) -> usize {
        self.board.iter().filter(|x| **x == Some(WHITE)).count()
    }

    pub fn pos_to_xy(&self, pos: usize) -> (i64, i64) {
        ((pos % self.map_width) as i64, (pos / self.map_width) as i64)
    }

    pub fn xy_to_pos(&self, x: i64, y: i64) -> usize {
        (x + y * self.map_width as i64) as usize
    }

    pub fn put_stone(&mut self, pos: usize) {
        let Some(color) = self.turn else { return };
        self.prev_pos = pos as i64;
        self.prev_color = Some(color);
        self.board[pos] = Some(color);

        let effects = self.effects(color, pos);
        for p in &effects {
            self.board[*p] = Some(color);
        }

        self.logs.push(Undo {
            color,
            pos,
            effects,
            turn: self.turn,
        });
        self.calc_turn();
    }

    fn calc_turn(&mut self) {
        let Some(prev) = self.prev_color else { return };
        self.turn = if self.can_put_somewhere(!prev) {
            Some(!prev)
        } else if self.can_put_somewhere(prev) {
            Some(prev)
        } else {
            None
        };
    }

    pub fn undo(&mut self) {
        let Some(undo) = self.logs.pop() else { return };
        self.prev_color = Some(undo.color);
        self.prev_pos = undo.pos as i64;
        self.board[undo.pos] = None;
        for pos in undo.effects {
            if let Some(c) = self.board[pos] {
                self.board[pos] = Some(!c);
            }
        }
        self.turn = undo.turn;
    }

    pub fn map_data_get(&self, pos: usize) -> MapCell {
        let (x, y) = self.pos_to_xy(pos);
        if x < 0 || y < 0 || x >= self.map_width as i64 || y >= self.map_height as i64 {
            return MapCell::Null;
        }
        self.map[pos]
    }

    pub fn get_puttable_places(&self, color: Color) -> Vec<usize> {
        (0..self.board.len())
            .filter(|&i| self.can_put(color, i))
            .collect()
    }

    pub fn can_put_somewhere(&self, color: Color) -> bool {
        !self.get_puttable_places(color).is_empty()
    }

    pub fn can_put(&self, color: Color, pos: usize) -> bool {
        if pos >= self.board.len() {
            return false;
        }
        // TS 版: board[pos] !== null → false。'-'/石以外 (undefined) の
        // マスは Rust 側では playable=false で、効果計算が null マスで
        // 打ち切られるため結果的に同じ判定になる
        if self.board[pos].is_some() {
            return false;
        }
        if self.opts.can_put_everywhere {
            // どこでも置けるモード
            return self.playable[pos] && self.map_data_get(pos) == MapCell::Empty;
        }
        !self.effects(color, pos).is_empty()
    }

    /// 指定マスに置いたときに反転する石の位置 (TS parity — ループ盤対応)
    pub fn effects(&self, color: Color, init_pos: usize) -> Vec<usize> {
        let enemy = !color;
        let diffs: [(i64, i64); 8] = [
            (0, -1),
            (1, -1),
            (1, 0),
            (1, 1),
            (0, 1),
            (-1, 1),
            (-1, 0),
            (-1, -1),
        ];

        let mut out = Vec::new();
        for (dx, dy) in diffs {
            let mut found: Vec<usize> = Vec::new();
            let (mut x, mut y) = self.pos_to_xy(init_pos);
            loop {
                x += dx;
                y += dy;

                if self.opts.looped_board {
                    let w = self.map_width as i64;
                    let h = self.map_height as i64;
                    let lx = ((x % w) + w) % w;
                    let ly = ((y % h) + h) % h;
                    if self.xy_to_pos(lx, ly) == init_pos {
                        // 一周して戻ってきたら挟める扱い (TS parity)
                        out.extend_from_slice(&found);
                        break;
                    }
                    x = lx;
                    y = ly;
                } else if x == -1
                    || y == -1
                    || x == self.map_width as i64
                    || y == self.map_height as i64
                {
                    break; // 盤外 — この方向は挟めない
                }

                let pos = self.xy_to_pos(x, y);
                if self.map_data_get(pos) == MapCell::Null {
                    break;
                }
                match self.board[pos] {
                    None => break,
                    Some(c) if c == enemy => found.push(pos),
                    Some(_) => {
                        out.extend_from_slice(&found);
                        break;
                    }
                }
            }
        }
        out
    }

    pub fn is_ended(&self) -> bool {
        self.turn.is_none()
    }

    /// 終了時の勝者。引き分けは None (TS parity: `isLlotheo ===
    /// (blackCount > whiteCount) ? WHITE : BLACK` — ロセオ時に黒が
    /// 多い=白勝ち、通常時に黒が多い=黒勝ちという XOR 的な判定)
    pub fn winner(&self) -> Option<Color> {
        if !self.is_ended() {
            return None;
        }
        if self.black_count() == self.white_count() {
            return None;
        }
        let black_more = self.black_count() > self.white_count();
        if self.opts.is_llotheo == black_more {
            Some(WHITE)
        } else {
            Some(BLACK)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn std_map() -> Vec<String> {
        vec![
            "--------".to_string(),
            "--------".to_string(),
            "--------".to_string(),
            "---wb---".to_string(),
            "---bw---".to_string(),
            "--------".to_string(),
            "--------".to_string(),
            "--------".to_string(),
        ]
    }

    #[test]
    fn initial_state() {
        let g = Game::new(&std_map(), Options::default());
        assert_eq!(g.black_count(), 2);
        assert_eq!(g.white_count(), 2);
        assert_eq!(g.turn, Some(BLACK));
        // 初期配置で黒が打てるのは 4 箇所
        assert_eq!(g.get_puttable_places(BLACK).len(), 4);
    }

    #[test]
    fn put_and_flip() {
        let mut g = Game::new(&std_map(), Options::default());
        // 黒: (2,3) = pos 26 に打つと (3,3) の白が反転
        let pos = g.xy_to_pos(2, 3);
        assert!(g.can_put(BLACK, pos));
        g.put_stone(pos);
        assert_eq!(g.black_count(), 4);
        assert_eq!(g.white_count(), 1);
        assert_eq!(g.turn, Some(WHITE));
    }

    #[test]
    fn undo_restores() {
        let mut g = Game::new(&std_map(), Options::default());
        let pos = g.xy_to_pos(2, 3);
        g.put_stone(pos);
        g.undo();
        assert_eq!(g.black_count(), 2);
        assert_eq!(g.white_count(), 2);
        assert_eq!(g.turn, Some(BLACK));
    }

    #[test]
    fn custom_map_void_cells() {
        // 'x' は配置不可マス
        let map = vec![
            "x-------".to_string(),
            "--------".to_string(),
            "--------".to_string(),
            "---wb---".to_string(),
            "---bw---".to_string(),
            "--------".to_string(),
            "--------".to_string(),
            "--------".to_string(),
        ];
        let g = Game::new(&map, Options::default());
        assert_eq!(g.map_data_get(0), MapCell::Null);
        assert!(!g.can_put(BLACK, 0));
    }
}

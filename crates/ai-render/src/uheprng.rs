//! UHEPRNG (Ultra High Entropy PRNG) のビット exact 移植。
//! 原作: Steve Gibson (GRC) / npm `random-seed` パッケージ。
//! TS 版 maze モジュールが `random-seed` でシード deterministic に
//! 迷路を生成しているため、同じシードから同じ迷路が出るよう
//! JavaScript の浮動小数点・ビット演算セマンティクスを忠実に再現する。
//!
//! 再現が必要な JS セマンティクス:
//! - `x >>> 0`: ToUint32 (trunc 後 mod 2^32、負数は wrap)
//! - `x | 0`: 32bit 整数への trunc (ここでは正の値のみ)
//! - 全ての数値は IEEE754 double (Rust f64 と同一)

/// JS の ToUint32 相当
fn to_uint32(x: f64) -> u32 {
    if !x.is_finite() || x == 0.0 {
        return 0;
    }
    // trunc してから 2^32 での剰余 (負数は wrap)
    let t = x.trunc();
    let m = t.rem_euclid(4294967296.0);
    m as u32
}

/// Mash ハッシュ (JS 版クロージャの状態 n を再現)
struct Mash {
    n: f64,
}

impl Mash {
    fn new() -> Self {
        Self { n: 4022871197.0 }
    }

    /// data なしで呼ぶと状態リセット (JS 版の mash() 無引数呼び出し)
    fn reset(&mut self) {
        self.n = 4022871197.0;
    }

    fn mash_u32(&mut self, data: u32) -> f64 {
        // JS 版は data.toString() して charCode 単位で回す。
        // 数値は文字列化されて渡されることに注意 (mash(Math.random()) 等)。
        // ここでは文字列経由のものと共用にするため直接は使わない。
        self.mash_str(&data.to_string())
    }

    fn mash_str(&mut self, data: &str) -> f64 {
        if data.is_empty() {
            self.reset();
            return 0.0;
        }
        for ch in data.chars() {
            self.n += f64::from(ch as u32);
            let mut h = 0.02519603282416938 * self.n;
            self.n = f64::from(to_uint32(h));
            h -= self.n;
            h *= self.n;
            self.n = f64::from(to_uint32(h));
            h -= self.n;
            self.n += h * 4294967296.0; // 2^32
        }
        f64::from(to_uint32(self.n)) * 2.3283064365386963e-10 // 2^-32
    }
}

/// random-seed の create(seed) 相当。
/// initState で内部状態をリセットしてから hashString(seed) するため、
/// 同じシード文字列からは常に同じ系列が得られる。
pub struct UhePrng {
    s: [f64; 48],
    c: f64,
    p: usize,
}

const O: usize = 48;

impl UhePrng {
    pub fn create(seed: &str) -> Self {
        let mut prng = Self {
            s: [0.0; O],
            c: 1.0,
            p: O,
        };
        // JS 版は mash が uheprng クロージャ内で単一インスタンスとして
        // 共有され、initState → hashString で状態が連続する。
        // initState の冒頭で mash() 無引数リセットが入るが、
        // その後の mash(' ') x48 で状態が進んだものが hashString に引き継がれる
        let mut mash = Mash::new();
        prng.init_state(&mut mash);
        prng.hash_string(&mut mash, seed);
        prng
    }

    fn init_state(&mut self, mash: &mut Mash) {
        mash.reset();
        for slot in &mut self.s {
            *slot = mash.mash_str(" ");
        }
        self.c = 1.0;
        self.p = O;
    }

    /// cleanString: 前後の空白と制御文字を除去 (JS 版と同等)
    fn clean_string(s: &str) -> String {
        s.trim().chars().filter(|c| *c as u32 > 0x1F).collect()
    }

    fn hash_string(&mut self, mash: &mut Mash, seed: &str) {
        let seed = Self::clean_string(seed);
        mash.mash_str(&seed); // 文字列全体で mash 状態を進める
        for ch in seed.chars() {
            let k = ch as u32;
            // 各文字を mash(k) — JS 版は数値を mash に渡す。
            // mash 内部で toString() されるため桁の文字列として処理される
            for slot in &mut self.s {
                *slot -= mash.mash_u32(k);
                if *slot < 0.0 {
                    *slot += 1.0;
                }
            }
        }
    }

    /// rawprng: MWC 心臓部。0.0 <= r < 1.0 の fraction を返す
    fn rawprng(&mut self) -> f64 {
        self.p += 1;
        if self.p >= O {
            self.p = 0;
        }
        let t = 1768863.0 * self.s[self.p] + self.c * 2.3283064365386963e-10;
        // JS: s[p] = t - (c = t | 0) — t|0 は trunc (正なので floor と同じ)
        self.c = t.trunc();
        self.s[self.p] = t - self.c;
        self.s[self.p]
    }

    /// random(range): 0..range-1 の整数 (JS 版と同じ 53bit 合成)
    pub fn rand(&mut self, range: u32) -> u32 {
        let hi = self.rawprng();
        let lo = self.rawprng();
        // (rawprng() * 0x200000 | 0) — trunc to int
        let lo21 = (lo * f64::from(0x200000)).trunc();
        let combined = hi + lo21 * 1.1102230246251565e-16; // 2^-53
        (f64::from(range) * combined).floor() as u32
    }
}

#[cfg(test)]
mod tests {
    use super::UhePrng;

    #[test]
    fn state_debug() {
        let mut p = UhePrng::create("2026-12-19");
        println!(
            "s0-3: {:.17},{:.17},{:.17},{:.17}",
            p.s[0], p.s[1], p.s[2], p.s[3]
        );
        println!("raw1: {:.17}", p.rawprng());
        println!("raw2: {:.17}", p.rawprng());
    }

    #[test]
    fn mash_debug() {
        let mut m = super::Mash::new();
        let v = m.mash_str(" ");
        assert_eq!(v, 0.8633289230056107, "mash(space)");
        let mut m3 = super::Mash::new();
        m3.reset();
        let arr: Vec<f64> = (0..4).map(|_| m3.mash_str(" ")).collect();
        assert_eq!(arr[0], 0.8633289230056107);
        assert_eq!(arr[1], 0.15019597788341343);
        assert_eq!(arr[2], 0.9176952994894236);
        assert_eq!(arr[3], 0.8970804729033262);
        let mut m4 = super::Mash::new();
        assert_eq!(m4.mash_str("2026-12-19"), 0.12991229305043817);
        assert_eq!(m4.mash_u32(50), 0.522278927732259);
        assert_eq!(m4.mash_u32(48), 0.6681821281090379);
    }

    #[test]
    fn matches_js_reference() {
        // node random-seed での実測値 (seed "2026-12-19")
        let mut a = UhePrng::create("2026-12-19");
        let seq: Vec<u32> = (0..10).map(|_| a.rand(1000)).collect();
        assert_eq!(seq, vec![304, 682, 332, 79, 396, 35, 424, 996, 119, 726]);
    }

    #[test]
    fn deterministic() {
        let mut a = UhePrng::create("2026-12-19");
        let mut b = UhePrng::create("2026-12-19");
        for _ in 0..100 {
            assert_eq!(a.rand(1000), b.rand(1000));
        }
    }

    #[test]
    fn different_seeds_differ() {
        let mut a = UhePrng::create("a");
        let mut b = UhePrng::create("b");
        let sa: Vec<u32> = (0..10).map(|_| a.rand(1000)).collect();
        let sb: Vec<u32> = (0..10).map(|_| b.rand(1000)).collect();
        assert_ne!(sa, sb);
    }

    #[test]
    fn range_bounds() {
        let mut a = UhePrng::create("test");
        for _ in 0..1000 {
            assert!(a.rand(9) < 9);
        }
    }
}

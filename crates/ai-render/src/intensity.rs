//! 震度階級の公式配色とラベル (気象庁配色指針 HPColorGuide_202007 表2-2、
//! 設計書 §4.2)。P2P の scale コード (10/20/.../70, 46) からの変換を提供する。

/// 震度スケール。P2P の整数コードに対応する。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Intensity {
    /// 震度情報なし (-1)
    Unknown,
    I1,
    I2,
    I3,
    I4,
    I5Lower, // 5弱
    I5Upper, // 5強
    I6Lower, // 6弱
    I6Upper, // 6強
    I7,
    /// 震度5弱以上と推定されるが震度未入電 (scale=46)
    Estimated5LowerOrMore,
}

impl Intensity {
    /// P2P scale コードからの変換
    pub fn from_scale(scale: i64) -> Self {
        match scale {
            10 => Self::I1,
            20 => Self::I2,
            30 => Self::I3,
            40 => Self::I4,
            45 => Self::I5Lower,
            46 => Self::Estimated5LowerOrMore,
            50 => Self::I5Upper,
            55 => Self::I6Lower,
            60 => Self::I6Upper,
            70 => Self::I7,
            _ => Self::Unknown,
        }
    }

    /// 表示ラベル
    pub fn label(&self) -> &'static str {
        match self {
            Self::Unknown => "-",
            Self::I1 => "1",
            Self::I2 => "2",
            Self::I3 => "3",
            Self::I4 => "4",
            Self::I5Lower => "5弱",
            Self::I5Upper => "5強",
            Self::I6Lower => "6弱",
            Self::I6Upper => "6強",
            Self::I7 => "7",
            Self::Estimated5LowerOrMore => "5弱?",
        }
    }

    /// 公式配色 (RGB HEX)
    pub fn color(&self) -> &'static str {
        match self {
            Self::Unknown => "#808080",
            Self::I1 => "#F2F2FF",
            Self::I2 => "#00AAFF",
            Self::I3 => "#0041FF",
            Self::I4 => "#FAE696",
            Self::I5Lower | Self::Estimated5LowerOrMore => "#FFE600",
            Self::I5Upper => "#FF9900",
            Self::I6Lower => "#FF2800",
            Self::I6Upper => "#A50021",
            Self::I7 => "#B40068",
        }
    }

    /// バッジ用の推奨文字色 (コントラスト確保)
    pub fn text_color(&self) -> &'static str {
        match self {
            Self::I1 | Self::I4 | Self::I5Lower | Self::I5Upper | Self::Estimated5LowerOrMore => {
                "#1A1A1A"
            }
            _ => "#FFFFFF",
        }
    }

    /// ソート・描画順用の強度ランク (大きいほど強い)
    pub fn rank(&self) -> u8 {
        match self {
            Self::Unknown => 0,
            Self::I1 => 1,
            Self::I2 => 2,
            Self::I3 => 3,
            Self::I4 => 4,
            Self::I5Lower => 5,
            // 未入電推定は 5弱と同格扱いだが表示上はやや下に
            Self::Estimated5LowerOrMore => 5,
            Self::I5Upper => 6,
            Self::I6Lower => 7,
            Self::I6Upper => 8,
            Self::I7 => 9,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scale_mapping() {
        assert_eq!(Intensity::from_scale(10), Intensity::I1);
        assert_eq!(Intensity::from_scale(45), Intensity::I5Lower);
        assert_eq!(Intensity::from_scale(46), Intensity::Estimated5LowerOrMore);
        assert_eq!(Intensity::from_scale(50), Intensity::I5Upper);
        assert_eq!(Intensity::from_scale(55), Intensity::I6Lower);
        assert_eq!(Intensity::from_scale(60), Intensity::I6Upper);
        assert_eq!(Intensity::from_scale(70), Intensity::I7);
        assert_eq!(Intensity::from_scale(-1), Intensity::Unknown);
    }

    #[test]
    fn ordering() {
        assert!(Intensity::I7.rank() > Intensity::I6Upper.rank());
        assert!(Intensity::I6Lower.rank() > Intensity::I5Upper.rank());
        assert!(Intensity::I5Upper.rank() > Intensity::I5Lower.rank());
    }
}

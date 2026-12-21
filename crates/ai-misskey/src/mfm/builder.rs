//! MFM ビルダ。現行 `src/utils/mfm.ts` の全関数を移植。

pub fn fg_color(text: &str, color_code: &str) -> String {
    format!("$[fg.color={color_code} {text}]")
}

pub fn bg_color(text: &str, color_code: &str) -> String {
    format!("$[bg.color={color_code} {text}]")
}

pub fn bold(text: &str) -> String {
    format!("**{text}**")
}

pub fn rainbow(text: &str, speed: Option<&str>) -> String {
    match speed {
        Some(s) => format!("$[rainbow.speed={s} {text}]"),
        None => format!("$[rainbow {text}]"),
    }
}

pub fn flip(text: &str, direction: Option<&str>) -> String {
    match direction {
        Some(d) => {
            let dirs: Vec<&str> = d.split("").filter(|s| !s.is_empty()).collect();
            format!("$[flip.{} {text}]", dirs.join(","))
        }
        None => format!("$[flip {text}]"),
    }
}

pub fn font(text: &str, font_name: &str) -> String {
    format!("$[font.{font_name} {text}]")
}

pub fn size(text: &str, size: u8) -> String {
    format!("$[x{size} {text}]")
}

fn anim(tag: &str, text: &str, speed: Option<&str>) -> String {
    match speed {
        Some(s) => format!("$[{tag}.speed={s} {text}]"),
        None => format!("$[{tag} {text}]"),
    }
}

pub fn tada(text: &str, speed: Option<&str>) -> String {
    anim("tada", text, speed)
}

pub struct SpinOptions<'a> {
    pub direction: Option<&'a str>,
    pub axis: Option<&'a str>,
    pub speed: Option<&'a str>,
}

pub fn spin(text: &str, options: Option<SpinOptions>) -> String {
    use std::fmt::Write as _;
    match options {
        Some(opts) => {
            let mut tag = "spin".to_string();
            if let Some(axis) = opts.axis {
                write!(tag, ".{axis}").unwrap();
            }
            if let Some(direction) = opts.direction {
                write!(tag, ".{direction}").unwrap();
            }
            if let Some(speed) = opts.speed {
                write!(tag, ".speed={speed}").unwrap();
            }
            format!("$[{tag} {text}]")
        }
        None => format!("$[spin {text}]"),
    }
}

pub fn jump(text: &str, speed: Option<&str>) -> String {
    anim("jump", text, speed)
}

pub fn bounce(text: &str, speed: Option<&str>) -> String {
    anim("bounce", text, speed)
}

pub fn shake(text: &str, speed: Option<&str>) -> String {
    anim("shake", text, speed)
}

pub fn jelly(text: &str, speed: Option<&str>) -> String {
    anim("jelly", text, speed)
}

pub fn twitch(text: &str, speed: Option<&str>) -> String {
    anim("twitch", text, speed)
}

pub fn blur(text: &str) -> String {
    format!("$[blur {text}]")
}

pub fn italic(text: &str) -> String {
    format!("*{text}*")
}

pub fn strike(text: &str) -> String {
    format!("~~{text}~~")
}

pub fn small(text: &str) -> String {
    format!("<small>{text}</small>")
}

pub fn ruby(text: &str, ruby_text: &str) -> String {
    format!("$[ruby {text} {ruby_text}]")
}

pub fn rotate(text: &str, degrees: f64) -> String {
    format!("$[rotate.deg={degrees} {text}]")
}

pub fn sparkle(text: &str) -> String {
    format!("$[sparkle {text}]")
}

pub fn plain(text: &str) -> String {
    format!("<plain>{text}</plain>")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builders_match_ts_output() {
        assert_eq!(fg_color("abc", "ff0000"), "$[fg.color=ff0000 abc]");
        assert_eq!(bold("abc"), "**abc**");
        assert_eq!(rainbow("abc", None), "$[rainbow abc]");
        assert_eq!(rainbow("abc", Some("5s")), "$[rainbow.speed=5s abc]");
        assert_eq!(flip("abc", Some("v")), "$[flip.v abc]");
        assert_eq!(flip("abc", Some("hv")), "$[flip.h,v abc]");
        assert_eq!(font("abc", "serif"), "$[font.serif abc]");
        assert_eq!(size("abc", 3), "$[x3 abc]");
        assert_eq!(tada("abc", None), "$[tada abc]");
        assert_eq!(ruby("漢字", "かんじ"), "$[ruby 漢字 かんじ]");
        assert_eq!(plain("$[x2 test]"), "<plain>$[x2 test]</plain>");
        assert_eq!(small("abc"), "<small>abc</small>");
        assert_eq!(italic("abc"), "*abc*");
        assert_eq!(strike("abc"), "~~abc~~");
    }

    #[test]
    fn spin_options() {
        let opts = SpinOptions {
            direction: Some("left"),
            axis: Some("y"),
            speed: Some("3s"),
        };
        assert_eq!(spin("abc", Some(opts)), "$[spin.y.left.speed=3s abc]");
        assert_eq!(spin("abc", None), "$[spin abc]");
    }
}

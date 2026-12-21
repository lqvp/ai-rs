use ai_render::japan_map::{draw_base_map, MapStyle, Projection, Viewport};
use ai_render::Canvas;

fn main() {
    let style = MapStyle::default();
    // 全国表示
    let vp = Viewport::japan();
    let proj = Projection::new(vp, 800.0, 600.0);
    let mut canvas = Canvas::with_background(800, 600, style.sea);
    draw_base_map(&mut canvas, &proj, &style);
    std::fs::write("/tmp/japan_full.png", canvas.to_png()).unwrap();

    // 自動ズーム (関東)
    let vp2 = Viewport::auto_zoom(&[(35.5, 139.5), (36.5, 140.5)]);
    let proj2 = Projection::new(vp2, 800.0, 600.0);
    let mut canvas2 = Canvas::with_background(800, 600, style.sea);
    draw_base_map(&mut canvas2, &proj2, &style);
    std::fs::write("/tmp/japan_kanto.png", canvas2.to_png()).unwrap();
    println!("written");
}

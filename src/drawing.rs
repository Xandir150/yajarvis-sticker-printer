//! SVG text or a picture in, one-bit printer raster out.
use image::{DynamicImage, ImageReader, Limits};
use resvg::{
    tiny_skia::{Color, FilterQuality, Pixmap, PixmapPaint, Transform},
    usvg::{ImageHrefResolver, Options, Tree, fontdb::Database},
};
use std::{io::Cursor, sync::Arc};

pub const WIDTH: u32 = 384;
const MARGIN: u32 = 8;
const SKETCH: u32 = 1024;
const MIN_ROWS: u32 = 80;
const MAX_ROWS: u32 = 400;
const MAX_SVG: usize = 32 * 1024;
const FONT: &str = "PT Sans";

/// 48 bytes per row, the lowest bit is the leftmost dot, 1 is black.
#[derive(Clone, Debug, PartialEq)]
pub struct Raster {
    pub rows: u32,
    pub bits: Vec<u8>,
}

pub struct Renderer(Options<'static>);

impl Renderer {
    pub fn new() -> Self {
        let mut fonts = Database::new();
        fonts.load_font_data(include_bytes!("../assets/PTSans-Bold.ttf").to_vec());
        fonts.set_serif_family(FONT);
        fonts.set_sans_serif_family(FONT);
        fonts.set_monospace_family(FONT);
        fonts.set_cursive_family(FONT);
        fonts.set_fantasy_family(FONT);
        Self(Options {
            font_family: FONT.into(),
            fontdb: Arc::new(fonts),
            // The default resolver reads local files: a drawing must not reach them.
            image_href_resolver: ImageHrefResolver {
                resolve_data: Box::new(|_, _, _| None),
                resolve_string: Box::new(|_, _| None),
            },
            ..Options::default()
        })
    }

    /// Errors are worded for the assistant, so that it can fix the drawing and call again.
    pub fn render(&self, svg: &str) -> Result<Raster, String> {
        let tree = Tree::from_str(&document(svg)?, &self.0).map_err(|e| format!("SVG с ошибкой: {e}. Исправь и вызови снова."))?;
        let size = tree.size();

        // First pass: find what is actually drawn, whatever canvas the assistant chose.
        let scale = SKETCH as f32 / size.width().max(size.height());
        let side = |v: f32| ((v * scale).ceil() as u32).clamp(1, SKETCH);
        let sketch = paint(&tree, Transform::from_scale(scale, scale), side(size.width()), side(size.height()));
        let (x, y, w, h) = ink(&sketch).ok_or("Рисунок пустой. Рисуй чёрным: stroke=\"black\" или fill=\"black\".")?;

        // Second pass: the drawing alone, as large as the tape allows.
        let zoom = ((WIDTH - 2 * MARGIN) as f32 / w).min((MAX_ROWS - 2 * MARGIN) as f32 / h);
        let rows = ((h * zoom).ceil() as u32 + 2 * MARGIN).clamp(MIN_ROWS, MAX_ROWS);
        let place = Transform::from_scale(scale, scale)
            .post_translate(-x - w / 2.0, -y - h / 2.0)
            .post_scale(zoom, zoom)
            .post_translate(WIDTH as f32 / 2.0, rows as f32 / 2.0);
        Ok(pack(&paint(&tree, place, WIDTH, rows)))
    }
}

/// A picture from the web in any usual format. The number, up to 1, tells how sure it is one figure on a clean background.
pub fn picture(file: &[u8]) -> Result<(Raster, f32), String> {
    let mut reader = ImageReader::new(Cursor::new(file)).with_guessed_format().map_err(|_| "картинка повреждена")?;
    let mut limits = Limits::default();
    limits.max_alloc = Some(96 * 1024 * 1024);
    reader.limits(limits);
    let mut colours = reader.decode().map_err(|_| "картинка повреждена")?.into_rgba8();
    for pixel in colours.pixels_mut() {
        let [r, g, b, a] = pixel.0.map(u32::from);
        let on_white = |c: u32| ((c * a + 255 * (255 - a)) / 255) as u8;
        pixel.0 = [on_white(r), on_white(g), on_white(b), 255];
    }
    let small = DynamicImage::from(colours).thumbnail(MAX_ROWS, MAX_ROWS).into_rgba8();
    let mut image = Pixmap::new(small.width(), small.height()).ok_or("картинка пустая")?;
    image.data_mut().copy_from_slice(&small);
    let plain = stretch(&mut image);
    let (x, y, w, h) = ink(&image).ok_or("картинка пустая")?;
    let single = if plain { largest_figure(&image) / (w * h) } else { 0.0 };
    // A row of characters may touch each other, but the row is wide.
    let single = if w > h * 1.3 { single * 0.4 } else { single };
    let zoom = ((WIDTH - 2 * MARGIN) as f32 / w).min((MAX_ROWS - 2 * MARGIN) as f32 / h);
    let rows = ((h * zoom).ceil() as u32 + 2 * MARGIN).clamp(MIN_ROWS, MAX_ROWS);
    let place = Transform::from_translate(-x - w / 2.0, -y - h / 2.0)
        .post_scale(zoom, zoom)
        .post_translate(WIDTH as f32 / 2.0, rows as f32 / 2.0);
    let mut page = Pixmap::new(WIDTH, rows).expect("page size is never zero");
    page.fill(Color::WHITE);
    let paint = PixmapPaint { quality: FilterQuality::Bilinear, ..PixmapPaint::default() };
    page.draw_pixmap(0, 0, image.as_ref(), &paint, place, None);
    Ok((pack(&page), single))
}

/// Grey from full black to full white, with a nearly white background made white.
/// Returns whether most of the border is background: a scene or a chequerboard is not.
fn stretch(image: &mut Pixmap) -> bool {
    let (width, height) = (image.width() as usize, image.height() as usize);
    let grey: Vec<u32> = (0..width * height).map(|i| luminance(image, i)).collect();
    let (low, high) = (*grey.iter().min().unwrap_or(&0), *grey.iter().max().unwrap_or(&255));
    let span = (high - low).max(1);
    let shades: Vec<u32> = grey.iter().map(|g| (g - low) * 255 / span).filter(|v| *v < 235).collect();
    let average = shades.iter().sum::<u32>() as f32 / shades.len().max(1) as f32 / 255.0;
    // A dark picture would come out as a black blot: lift its middle tones, keep its black lines.
    let lift = (0.5_f32.ln() / average.clamp(0.01, 0.99).ln()).clamp(0.5, 1.0);
    let (mut border, mut white) = (0, 0);
    for (i, (pixel, grey)) in image.data_mut().chunks_exact_mut(4).zip(&grey).enumerate() {
        let value = (grey - low) * 255 / span;
        let value = if value >= 235 { 255 } else { ((value as f32 / 255.0).powf(lift) * 255.0) as u8 };
        pixel.copy_from_slice(&[value, value, value, 255]);
        let (x, y) = (i % width, i / width);
        if x == 0 || y == 0 || x == width - 1 || y == height - 1 {
            border += 1;
            white += (value == 255) as usize;
        }
    }
    white * 10 >= border * 7
}

/// The box around the largest connected figure, in square dots. In a crowd or a set it is a small part of the whole.
fn largest_figure(image: &Pixmap) -> f32 {
    let (width, height) = (image.width() as usize, image.height() as usize);
    let mut left: Vec<bool> = (0..width * height).map(|i| luminance(image, i) < 224).collect();
    let mut largest = 0;
    for start in 0..left.len() {
        if !std::mem::take(&mut left[start]) {
            continue;
        }
        let (mut x0, mut y0, mut x1, mut y1) = (width, height, 0, 0);
        let mut queue = vec![start];
        while let Some(i) = queue.pop() {
            let (x, y) = (i % width, i / width);
            (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x + 1), y1.max(y + 1));
            for ny in y.saturating_sub(1)..(y + 2).min(height) {
                for nx in x.saturating_sub(1)..(x + 2).min(width) {
                    if std::mem::take(&mut left[ny * width + nx]) {
                        queue.push(ny * width + nx);
                    }
                }
            }
        }
        largest = largest.max((x1 - x0) * (y1 - y0));
    }
    largest as f32
}

/// Assistants wrap SVG in Markdown or send bare shapes now and then.
fn document(svg: &str) -> Result<String, String> {
    if svg.len() > MAX_SVG {
        return Err("Рисунок слишком большой. Упрости его до 32 КБ.".into());
    }
    let xmlns = "xmlns=\"http://www.w3.org/2000/svg\"";
    let Some(start) = svg.find("<svg") else {
        return Ok(format!("<svg {xmlns} viewBox=\"0 0 {WIDTH} {WIDTH}\">{svg}</svg>"));
    };
    let end = svg.rfind("</svg>").map_or(svg.len(), |i| i + 6);
    let body = svg.get(start..end).ok_or("SVG повреждён. Пришли его целиком.")?;
    Ok(if body.contains("xmlns=") { body.into() } else { body.replacen("<svg", &format!("<svg {xmlns}"), 1) })
}

fn paint(tree: &Tree, place: Transform, width: u32, rows: u32) -> Pixmap {
    let mut page = Pixmap::new(width, rows).expect("page size is never zero");
    page.fill(Color::WHITE);
    resvg::render(tree, place, &mut page.as_mut());
    page
}

fn luminance(page: &Pixmap, i: usize) -> u32 {
    let p = page.pixels()[i];
    (p.red() as u32 * 299 + p.green() as u32 * 587 + p.blue() as u32 * 114) / 1000
}

fn ink(page: &Pixmap) -> Option<(f32, f32, f32, f32)> {
    let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0, 0);
    for i in 0..page.pixels().len() {
        if luminance(page, i) < 224 {
            let (x, y) = (i as u32 % page.width(), i as u32 / page.width());
            (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x + 1), y1.max(y + 1));
        }
    }
    (x1 > 0).then(|| (x0 as f32, y0 as f32, (x1 - x0) as f32, (y1 - y0) as f32))
}

/// Dark is black, light is white, colours in between become a dot pattern.
fn pack(page: &Pixmap) -> Raster {
    const BAYER: [[u32; 4]; 4] = [[0, 8, 2, 10], [12, 4, 14, 6], [3, 11, 1, 9], [15, 7, 13, 5]];
    let mut bits = vec![0; page.pixels().len() / 8];
    for i in 0..page.pixels().len() {
        let (x, y) = (i % WIDTH as usize, i / WIDTH as usize);
        if luminance(page, i) < 80 + BAYER[y % 4][x % 4] * 10 {
            bits[i / 8] |= 1 << (i % 8);
        }
    }
    Raster { rows: page.height(), bits }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Dark squares with these corners on a nearly white page.
    fn squares(corners: &[(usize, usize)], side: usize) -> Vec<u8> {
        let mut page = Pixmap::new(100, 100).unwrap();
        page.fill(Color::from_rgba8(250, 250, 250, 255));
        for i in 0..10_000 {
            if corners.iter().any(|(x, y)| (*x..x + side).contains(&(i % 100)) && (*y..y + side).contains(&(i / 100))) {
                page.data_mut()[i * 4..i * 4 + 3].copy_from_slice(&[0, 0, 0]);
            }
        }
        page.encode_png().unwrap()
    }

    pub fn png() -> Vec<u8> {
        squares(&[(30, 30)], 40)
    }

    #[test]
    fn a_crowd_is_not_one_figure() {
        assert!(picture(&squares(&[(10, 10), (60, 10), (10, 60), (60, 60)], 30)).unwrap().1 < 0.2);
        assert!(picture(&squares(&[(10, 10), (35, 10), (60, 10)], 30)).unwrap().1 < 0.5);
    }

    #[test]
    fn a_found_picture_fills_the_tape_without_its_background() {
        let (r, single) = picture(&png()).unwrap();
        assert!(single > 0.9 && (380..=400).contains(&r.rows), "{}", r.rows);
        assert!(!black(&r, 2, 200) && black(&r, 20, 200) && black(&r, 364, 200) && !black(&r, 381, 200));
        assert!(picture(b"???").is_err());
    }

    fn black(r: &Raster, x: usize, y: usize) -> bool {
        r.bits[y * 48 + x / 8] >> (x % 8) & 1 == 1
    }

    #[test]
    fn fills_the_tape_with_the_drawing_alone() {
        let r = Renderer::new().render("```svg\n<svg viewBox='0 0 1000 1000'><rect width='1000' height='1000' fill='white'/><rect x='700' y='700' width='100' height='50'/></svg>\n```").unwrap();
        assert_eq!(r.bits.len(), r.rows as usize * 48);
        assert!((190..=210).contains(&r.rows), "{}", r.rows);
        assert!(!black(&r, 2, 100) && black(&r, 14, 100) && black(&r, 369, 100) && !black(&r, 381, 100));
    }

    #[test]
    fn no_drawing_is_longer_than_the_limit() {
        let r = Renderer::new();
        for svg in ["<svg viewBox='0 0 100 900'><rect width='100' height='900'/></svg>", include_str!("../assets/cat.svg")] {
            assert_eq!(r.render(svg).unwrap().rows, 400);
        }
    }

    #[test]
    fn accepts_bare_shapes_and_draws_russian_text_in_any_font() {
        let draw = |s: &str| Renderer::new().render(s).unwrap();
        assert!(draw("<circle cx='100' cy='100' r='50'/>").rows > 300);
        let text = draw("<text x='10' y='60' font-family='Arial' font-size='40'>Ёжик</text>");
        assert!(text.bits.iter().map(|b| b.count_ones()).sum::<u32>() > 2000);
    }

    #[test]
    fn tells_the_assistant_what_is_wrong() {
        let r = Renderer::new();
        assert!(r.render("<svg viewBox='0 0 9 9'><circle").unwrap_err().contains("ошибкой"));
        assert!(r.render("<circle r='9' fill='white'/>").unwrap_err().contains("пустой"));
        assert!(r.render("<image href='/etc/hosts' width='9' height='9'/>").unwrap_err().contains("пустой"));
        assert!(r.render(&"x".repeat(MAX_SVG + 1)).unwrap_err().contains("большой"));
        assert!(r.render("<svg viewBox='0 0 1000000 1'><rect width='1000000' height='1'/></svg>").unwrap_err().contains("пустой"));
    }
}

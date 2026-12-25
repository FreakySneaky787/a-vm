// SPDX-License-Identifier: Apache-2.0

use std::time::Duration;

use super::*;

type Pixel = [u8; 4];

const WHITE: Pixel = [255, 255, 255, 255];
const BLACK: Pixel = [0, 0, 0, 255];
const CLEAR: Pixel = [9, 9, 9, 0];
const TIME: Duration = Duration::from_secs(20);

/// A picture as its pixels, to draw and to cut in.
#[derive(Clone)]
struct Canvas {
    width: u32,
    height: u32,
    pixels: Vec<Pixel>,
}

impl Canvas {
    fn new(width: u32, height: u32, of: Pixel) -> Self {
        Canvas {
            width,
            height,
            pixels: vec![of; (width * height) as usize],
        }
    }

    fn at(&mut self, x: u32, y: u32) -> &mut Pixel {
        &mut self.pixels[(y * self.width + x) as usize]
    }

    fn fill(&mut self, x: u32, y: u32, width: u32, height: u32, of: Pixel) {
        for y in y..y + height {
            for x in x..x + width {
                *self.at(x, y) = of;
            }
        }
    }

    fn cut(&self, x: u32, y: u32, width: u32, height: u32) -> Self {
        let row = |y: u32| {
            let from = (y * self.width + x) as usize;
            &self.pixels[from..from + width as usize]
        };
        Canvas {
            width,
            height,
            pixels: (y..y + height).flat_map(row).copied().collect(),
        }
    }

    fn png(&self) -> Vec<u8> {
        encode(self.width, self.height, self.pixels.as_flattened())
    }

    fn shot(&self) -> Shot {
        Shot::read(&self.png()).unwrap()
    }

    fn excerpt(&self) -> Excerpt {
        Excerpt::read(&self.png()).unwrap()
    }
}

fn encode(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(rgba).unwrap();
    writer.finish().unwrap();
    out
}

/// The window of a to-do program in a Windows 11 VM: with two ticks, after
/// it was opened again, and in another VM.
fn window(name: &str) -> Canvas {
    let file = format!("{}/tests/fixtures/{name}.png", env!("CARGO_MANIFEST_DIR"));
    let (width, height, pixels) = decode(&std::fs::read(file).unwrap()).unwrap();
    Canvas {
        width,
        height,
        pixels,
    }
}

fn place(x: u32, y: u32) -> Place {
    Place { x, y }
}

/// A plain screen with a black sign of 6 x 6 pixels at each place.
fn signs(places: &[(u32, u32)]) -> Canvas {
    let mut screen = Canvas::new(200, 120, WHITE);
    for (x, y) in places {
        screen.fill(*x, *y, 6, 6, BLACK);
    }
    screen
}

#[test]
fn an_excerpt_is_found_where_it_is() {
    let screen = signs(&[(50, 40)]);
    let excerpt = screen.cut(47, 38, 12, 10).excerpt();
    assert_eq!(excerpt.size(), (12, 10));
    assert_eq!(find(&excerpt, &screen.shot(), 9), [place(47, 38)]);
    assert_eq!(find(&excerpt, &signs(&[]).shot(), 9), []);
    // Somewhere else, and at each edge.
    for (x, y) in [(3, 2), (191, 2), (3, 112), (191, 112)] {
        let moved = signs(&[(x, y)]).shot();
        assert_eq!(find(&excerpt, &moved, 9), [place(x - 3, y - 2)]);
    }
    // Half outside is not there.
    assert_eq!(find(&excerpt, &signs(&[(1, 40)]).shot(), 9), []);
}

#[test]
fn every_place_is_named_until_there_are_enough() {
    let screen = signs(&[(150, 80), (50, 40), (150, 40)]);
    let excerpt = screen.cut(147, 78, 12, 10).excerpt();
    let all = [place(47, 38), place(147, 38), place(147, 78)];
    assert_eq!(find(&excerpt, &screen.shot(), 9), all);
    assert_eq!(find(&excerpt, &screen.shot(), 2), all[..2]);
}

#[test]
fn a_pixel_in_a_thousand_may_differ() {
    // 60 x 40 = 2400 pixels: two may differ. 40 x 30 = 1200: one. 30 x 30: none.
    for (width, height, may) in [(60, 40, 2), (40, 30, 1), (30, 30, 0), (90, 50, 2)] {
        let screen = signs(&[(50, 40)]);
        let excerpt = screen.cut(40, 30, width, height).excerpt();
        for differ in 0..4 {
            let mut other = screen.clone();
            for i in 0..differ {
                *other.at(51 + i, 41) = WHITE;
            }
            let found = !find(&excerpt, &other.shot(), 9).is_empty();
            assert_eq!(found, differ <= may, "{width}x{height}, {differ} differ");
        }
    }
}

#[test]
fn a_shade_that_nobody_sees_is_no_difference() {
    let screen = signs(&[(50, 40)]);
    let excerpt = screen.cut(47, 38, 12, 10).excerpt();
    for (by, same) in [(16, true), (17, false)] {
        for colour in 0..3 {
            let mut other = screen.clone();
            let pixel = other.at(52, 42);
            pixel[colour] = by;
            let found = !find(&excerpt, &other.shot(), 9).is_empty();
            assert_eq!(found, same, "{by} of colour {colour}");
        }
    }
}

#[test]
fn what_is_transparent_is_not_compared() {
    let mut cut = signs(&[(50, 40)]).cut(47, 38, 20, 10);
    cut.fill(12, 0, 8, 10, CLEAR);
    let excerpt = cut.excerpt();
    let mut screen = signs(&[(50, 40)]);
    screen.fill(60, 38, 5, 8, [200, 0, 0, 255]);
    assert_eq!(find(&excerpt, &screen.shot(), 9), [place(47, 38)]);
    // The rest still is.
    *screen.at(50, 40) = WHITE;
    assert_eq!(find(&excerpt, &screen.shot(), 9), []);
}

#[test]
fn an_excerpt_larger_than_the_screen_is_nowhere() {
    let excerpt = signs(&[(50, 40)]).excerpt();
    for (width, height) in [(199, 120), (200, 119), (8, 8)] {
        let small = Canvas::new(width, height, WHITE).shot();
        assert_eq!(find(&excerpt, &small, 9), []);
        assert_eq!(excerpt.closest_in(&small, TIME), None);
    }
    let same = signs(&[(50, 40)]).shot();
    assert_eq!(find(&excerpt, &same, 9), [place(0, 0)]);
}

fn find(excerpt: &Excerpt, shot: &Shot, most: usize) -> Vec<Place> {
    excerpt.find_in(shot, most, &mut || true).unwrap()
}

fn refused(png: &[u8]) -> String {
    Excerpt::read(png).expect_err("it is refused")
}

#[test]
fn a_file_that_is_no_excerpt_is_refused_with_a_reason() {
    let good = signs(&[(50, 40)]).cut(47, 38, 12, 10);
    for (png, says) in [
        (b"GIF89a".to_vec(), "no PNG"),
        (Vec::new(), "no PNG"),
        (good.cut(0, 0, 7, 10).png(), "7x10"),
        (good.cut(0, 0, 12, 7).png(), "12x7"),
        (Canvas::new(4097, 8, WHITE).png(), "4096"),
        (Canvas::new(8, 4097, WHITE).png(), "4096"),
        // An empty area would be found nearly everywhere.
        (Canvas::new(40, 40, WHITE).png(), "none of its pixels"),
        (Canvas::new(40, 40, CLEAR).png(), "none of its pixels"),
    ] {
        let why = refused(&png);
        assert!(why.contains(says), "{why}");
    }
    let whole = signs(&[(50, 40)]).png();
    let why = refused(&whole[..whole.len() / 2]);
    assert!(why.contains("damaged"), "{why}");
}

#[test]
fn an_excerpt_needs_something_to_be_told_by() {
    let with = |pixels: u32, colour: Pixel| {
        let mut canvas = Canvas::new(40, 40, WHITE);
        for i in 0..pixels {
            *canvas.at(i % 40, i / 40) = colour;
        }
        canvas.png()
    };
    assert!(Excerpt::read(&with(20, BLACK)).is_ok());
    assert!(refused(&with(19, BLACK)).contains("only 19 of its pixels"));
    // A shade of the same colour does not count.
    assert!(refused(&with(400, [239, 239, 239, 255])).contains("none of its pixels"));
}

/// Some programs save every eighth pixel first.
#[test]
fn an_interlaced_png_is_read() {
    let file = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/interlaced.png");
    let excerpt = Excerpt::read(&std::fs::read(file).unwrap()).unwrap();
    assert_eq!(excerpt.size(), (12, 10));
    let screen = signs(&[(50, 40)]).shot();
    assert_eq!(find(&excerpt, &screen, 9), [place(47, 38)]);
}

/// The size is read before anything is unpacked.
#[test]
fn a_file_that_claims_to_be_huge_is_refused_at_once() {
    let mut png = signs(&[(50, 40)]).png();
    png[16..24].copy_from_slice(&[0, 1, 0, 0, 0, 1, 0, 0]);
    let why = refused(&png);
    assert!(why.contains("65536x65536"), "{why}");
}

#[test]
fn the_largest_excerpt_is_read() {
    let largest = |width: u32, height: u32| {
        let mut canvas = Canvas::new(width, height, WHITE);
        canvas.fill(width - 40, height - 40, 10, 10, BLACK);
        canvas
    };
    for (width, height) in [(4096, 1024), (2048, 2048)] {
        assert_eq!(largest(width, height).excerpt().size(), (width, height));
    }
    // A small file can unpack to very much.
    let why = refused(&largest(2048, 2049).png());
    assert!(
        why.contains("2048x2049") && why.contains("4 million"),
        "{why}"
    );
}

#[test]
fn every_kind_of_png_is_read() {
    let grey: Vec<u8> = (0..32 * 16)
        .map(|i| if i % 32 < 16 { 0 } else { 255 })
        .collect();
    let mut kinds: Vec<(&str, Vec<u8>)> = Vec::new();
    let mut add = |name, colour, depth, palette: Option<&[u8]>, data: &[u8]| {
        let mut out = Vec::new();
        let mut encoder = png::Encoder::new(&mut out, 32, 16);
        encoder.set_color(colour);
        encoder.set_depth(depth);
        if let Some(p) = palette {
            encoder.set_palette(p.to_vec());
        }
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(data).unwrap();
        writer.finish().unwrap();
        kinds.push((name, out));
    };
    use png::{BitDepth, ColorType};
    let each = |n: usize, last: &[u8]| -> Vec<u8> {
        (grey.iter())
            .flat_map(|g| [vec![*g; n], last.to_vec()].concat())
            .collect()
    };
    add("grey", ColorType::Grayscale, BitDepth::Eight, None, &grey);
    add(
        "grey 16",
        ColorType::Grayscale,
        BitDepth::Sixteen,
        None,
        &each(2, &[]),
    );
    let bits: Vec<u8> = (0..16).flat_map(|_| [0, 0, 255, 255]).collect();
    add("grey 1", ColorType::Grayscale, BitDepth::One, None, &bits);
    add(
        "grey+alpha",
        ColorType::GrayscaleAlpha,
        BitDepth::Eight,
        None,
        &each(1, &[255]),
    );
    add("rgb", ColorType::Rgb, BitDepth::Eight, None, &each(3, &[]));
    add(
        "rgba 16",
        ColorType::Rgba,
        BitDepth::Sixteen,
        None,
        &each(6, &[255, 255]),
    );
    let palette = [255, 255, 255, 0, 0, 0];
    let index: Vec<u8> = grey.iter().map(|g| u8::from(*g == 0)).collect();
    add(
        "palette",
        ColorType::Indexed,
        BitDepth::Eight,
        Some(&palette),
        &index,
    );

    let mut screen = Canvas::new(100, 60, WHITE);
    screen.fill(40, 20, 16, 16, BLACK);
    let shot = screen.shot();
    for (name, png) in kinds {
        let excerpt = Excerpt::read(&png).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(find(&excerpt, &shot, 9), [place(40, 20)], "{name}");
        Shot::read(&png).unwrap_or_else(|e| panic!("{name}: {e}"));
    }
}

#[test]
fn the_closest_place_says_how_much_differs() {
    let screen = signs(&[(50, 40)]);
    let excerpt = screen.cut(47, 38, 12, 10).excerpt();
    let mut other = screen.clone();
    other.fill(50, 40, 3, 2, WHITE);
    let closest = excerpt.closest_in(&other.shot(), TIME).unwrap();
    assert_eq!((closest.place, closest.differ), (place(47, 38), 6));
    assert_eq!(excerpt.compared(), 120);
}

#[test]
fn a_real_window_is_found_again() {
    let ticked = window("ticked");
    // The ticked task, in the same window of another VM.
    let task = ticked.cut(26, 86, 74, 14).excerpt();
    assert_eq!(find(&task, &ticked.shot(), 9), [place(26, 86)]);
    assert_eq!(find(&task, &window("other-vm").shot(), 9), [place(26, 86)]);
    // It is no longer ticked: the closest place is the right one.
    let again = window("opened-again");
    assert_eq!(find(&task, &again.shot(), 9), []);
    let closest = task.closest_in(&again.shot(), TIME).unwrap();
    assert_eq!(closest.place, place(26, 86));
    assert!((20..200).contains(&closest.differ), "{closest:?}");
    // One pixel of the button has another blue after the window opened again.
    let add = ticked.cut(305, 49, 78, 23).excerpt();
    assert_eq!(find(&add, &again.shot(), 9), [place(305, 49)]);
    // An empty box is in front of three tasks.
    let empty = again.cut(28, 87, 13, 13).excerpt();
    let boxes = [place(28, 87), place(28, 102), place(28, 132)];
    assert_eq!(find(&empty, &again.shot(), 9), boxes);
    // Windows draws the round corners of a box darker when it draws them
    // again, and that is seen: cut inside of them.
    let ticked_box = again.cut(28, 117, 13, 13).excerpt();
    assert_eq!(find(&ticked_box, &ticked.shot(), 9), []);
    assert_eq!(
        ticked_box.closest_in(&ticked.shot(), TIME).unwrap().differ,
        8
    );
    // Too little to be told by.
    let tick = refused(&again.cut(30, 119, 9, 9).png());
    assert!(tick.contains("only 13 of its pixels"), "{tick}");
}

/// Every colour in between is the same as both by the rule, so an area of it
/// would show the excerpt everywhere.
#[test]
fn a_faint_sign_is_refused() {
    let grey = |g: u8| [g, g, g, 255];
    let sign = |ground: u8, sign: u8| {
        let mut canvas = Canvas::new(40, 40, grey(ground));
        canvas.fill(10, 10, 12, 12, grey(sign));
        canvas
    };
    for (ground, on_it) in [(100, 120), (240, 221), (100, 132)] {
        let why = refused(&sign(ground, on_it).png());
        assert!(why.contains("none of its pixels"), "{why}");
    }
    let seen = sign(100, 133).excerpt();
    for between in 100..=133 {
        let plain = Canvas::new(60, 60, grey(between)).shot();
        assert_eq!(find(&seen, &plain, 9), [], "{between}");
    }
}

/// Where every place looks nearly right, one look can take a minute.
#[test]
fn a_search_ends_when_nobody_waits_for_it() {
    let mut screen = Canvas::new(1280, 800, WHITE);
    for x in (0..1280).step_by(2) {
        screen.fill(x, 0, 1, 800, BLACK);
    }
    let mut cut = screen.cut(0, 0, 400, 300);
    for (x, y) in [(101, 50), (201, 150), (301, 250), (51, 280)] {
        cut.fill(x, y, 1, 1, BLACK);
    }
    let (shot, excerpt) = (screen.shot(), cut.excerpt());
    let started = std::time::Instant::now();
    let mut asked = 0;
    let found = excerpt.find_in(&shot, 9, &mut || {
        asked += 1;
        asked < 3
    });
    assert_eq!((found, asked), (None, 3));
    assert!(started.elapsed() < Duration::from_secs(5));
}

/// Patterns are where a simple search takes a minute.
#[test]
fn the_search_is_quick_where_everything_looks_alike() {
    let stripes = |width: u32, height: u32| {
        let mut canvas = Canvas::new(width, height, WHITE);
        for x in (0..width).filter(|x| x % 8 < 4) {
            canvas.fill(x, 0, 1, height, BLACK);
        }
        canvas
    };
    let halves = |width: u32, height: u32| {
        let mut canvas = Canvas::new(width, height, WHITE);
        canvas.fill(0, 0, width / 2, height, BLACK);
        canvas
    };
    let mut marked = stripes(400, 300);
    marked.fill(200, 280, 5, 5, [255, 0, 0, 255]);
    let mut half = halves(400, 300);
    half.fill(390, 290, 5, 5, [255, 0, 0, 255]);
    for (name, screen, cut) in [
        ("stripes", stripes(1920, 1080), marked),
        ("halves", halves(1920, 1080), half),
        ("plain", Canvas::new(1920, 1080, BLACK), halves(800, 600)),
    ] {
        let (shot, excerpt) = (screen.shot(), cut.excerpt());
        let started = std::time::Instant::now();
        assert_eq!(find(&excerpt, &shot, 9), [], "{name}");
        let took = started.elapsed();
        assert!(took < Duration::from_secs(2), "{name}: {took:?}");
    }
}

#[test]
fn the_closest_place_is_looked_for_in_its_time_only() {
    let excerpt = window("ticked").excerpt();
    let started = std::time::Instant::now();
    let screen = Canvas::new(1920, 1080, WHITE).shot();
    excerpt.closest_in(&screen, Duration::ZERO);
    assert!(started.elapsed() < Duration::from_secs(1));
}

fn area(x: u32, y: u32, width: u32, height: u32) -> Area {
    Area {
        x,
        y,
        width,
        height,
    }
}

#[test]
fn what_is_cut_is_found_where_it_was() {
    let mut screen = signs(&[]);
    for (i, (x, y)) in (1..).zip([(0, 0), (194, 0), (0, 114), (194, 114), (90, 50)]) {
        screen.fill(x, y, 6, 6, [40 * i, 0, 0, 255]);
    }
    let shot = screen.shot();
    // In every corner, in the middle, and the whole picture.
    for (x, y, width, height) in [
        (0, 0, 12, 10),
        (188, 0, 12, 10),
        (0, 110, 12, 10),
        (188, 110, 12, 10),
        (87, 48, 12, 10),
        (0, 0, 200, 120),
    ] {
        let cut = shot.cut(area(x, y, width, height)).unwrap();
        let excerpt = Excerpt::read(&cut).unwrap();
        assert_eq!(excerpt.size(), (width, height));
        assert_eq!(find(&excerpt, &shot, 9), [place(x, y)]);
        // Not one pixel is another.
        let (_, _, pixels) = decode(&cut).unwrap();
        assert_eq!(pixels, screen.cut(x, y, width, height).pixels);
    }
}

#[test]
fn an_area_that_is_not_on_the_picture_is_refused() {
    let shot = signs(&[(50, 40)]).shot();
    for wrong in [
        area(189, 0, 12, 10),
        area(0, 111, 12, 10),
        area(200, 0, 1, 1),
        area(0, 0, 201, 121),
        area(u32::MAX, 0, 12, 10),
        area(8, 8, u32::MAX, u32::MAX),
    ] {
        let why = shot.cut(wrong).unwrap_err();
        assert!(why.contains("200x120"), "{why}");
    }
    for empty in [area(0, 0, 0, 10), area(0, 0, 10, 0)] {
        let why = shot.cut(empty).unwrap_err();
        assert!(why.contains("empty"), "{why}");
    }
}

/// Cut in one VM, found in another.
#[test]
fn an_excerpt_of_a_real_window_is_found_in_another_vm() {
    let cut = (window("ticked").shot().cut(area(26, 86, 74, 14))).unwrap();
    let excerpt = Excerpt::read(&cut).unwrap();
    let other = window("other-vm").shot();
    assert_eq!(find(&excerpt, &other, 9), [place(26, 86)]);
}

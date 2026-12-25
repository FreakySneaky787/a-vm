// SPDX-License-Identifier: Apache-2.0

//! Finds an excerpt of a picture in a picture of a VM's screen (ADR-0044),
//! and cuts one out.
//!
//! No I/O and no waiting: a [`Shot`] is what the screen showed at one
//! moment, an [`Excerpt`] what somebody cut out of such a picture. Two pixels
//! are the same when nobody sees a difference, and very few may differ: a
//! program does not draw itself to the pixel the same every time, but a comma
//! and a full stop are only three pixels apart.
//!
//! What is read here can come from a guest or from anybody's project, so
//! sizes are checked before anything is unpacked.

use std::collections::BinaryHeap;
use std::io::Cursor;
use std::time::{Duration, Instant};

use avm_domain::png::png_size;

/// The largest file of an excerpt.
pub const MAX_FILE_BYTES: usize = 4 << 20;
/// The longest and the shortest side of an excerpt.
pub const SIDE: (u32, u32) = (8, 4096);
/// The most pixels of an excerpt: a small file can unpack to very much.
pub const MAX_PIXELS: u32 = 4 << 20;
/// So many pixels must stand out from the excerpt's most common colour.
/// Without them it would be found on every empty area.
pub const MIN_MARKS: usize = 20;
/// Two pixels are the same if no colour differs by more, of 255.
const SHADE: u8 = 16;
/// One compared pixel in so many may differ, and never more than
/// [`MAX_DIFFER`].
const ONE_IN: usize = 1000;
const MAX_DIFFER: usize = 2;

/// For [`Excerpt::closest_in`]: how many pixels are compared everywhere, and
/// at how many of the best places all of them.
const SAMPLES: usize = 96;
const BEST: usize = 64;

/// So many pixels of each kind of colour are compared before all others.
const ROUNDS: u32 = 16;

type Colour = [u8; 3];

fn same(a: Colour, b: Colour) -> bool {
    (0..3).all(|i| a[i].abs_diff(b[i]) <= SHADE)
}

/// Whether no colour is the same as both. An area of one colour then differs
/// from one of the two.
fn apart(a: Colour, b: Colour) -> bool {
    (0..3).any(|i| a[i].abs_diff(b[i]) > 2 * SHADE)
}

/// What the screen showed at one moment.
pub struct Shot {
    width: u32,
    height: u32,
    pixels: Vec<Colour>,
}

impl Shot {
    /// Reads a picture of the screen, as QEMU writes it.
    pub fn read(png: &[u8]) -> Result<Self, String> {
        let (width, height, pixels) = decode(png)?;
        Ok(Shot {
            width,
            height,
            pixels: pixels.into_iter().map(|[r, g, b, _]| [r, g, b]).collect(),
        })
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// The pixels of `area` as a PNG file of their own. Whether that is an
    /// excerpt, [`Excerpt::read`] says.
    pub fn cut(&self, area: Area) -> Result<Vec<u8>, String> {
        let Area {
            x,
            y,
            width,
            height,
        } = area;
        let named = format!("the area [{x}, {y}, {width}, {height}]");
        if width == 0 || height == 0 {
            return Err(format!("{named} is empty"));
        }
        let ends =
            |from: u32, side: u32, all: u32| from.checked_add(side).is_some_and(|e| e <= all);
        if !ends(x, width, self.width) || !ends(y, height, self.height) {
            return Err(format!(
                "{named} is not all on the picture, which has {}x{} pixels",
                self.width, self.height
            ));
        }
        let row = |y: u32| {
            let from = (y * self.width + x) as usize;
            &self.pixels[from..from + width as usize]
        };
        let pixels: Vec<Colour> = (y..y + height).flat_map(row).copied().collect();
        let mut file = Vec::new();
        let mut encoder = png::Encoder::new(&mut file, width, height);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let write = |encoder: png::Encoder<'_, &mut Vec<u8>>| {
            let mut writer = encoder.write_header()?;
            writer.write_image_data(pixels.as_flattened())?;
            writer.finish()
        };
        write(encoder).map_err(|e| format!("{named} could not be saved: {e}"))?;
        Ok(file)
    }
}

/// A part of a picture, in pixels from its top left corner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Area {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// The top left corner of an excerpt in a [`Shot`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Place {
    pub x: u32,
    pub y: u32,
}

/// The place where a screen comes closest to an excerpt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Closest {
    pub place: Place,
    /// How many of the [`compared`](Excerpt::compared) pixels differ there.
    pub differ: usize,
}

/// A small part of a picture that a step looks for.
#[derive(Debug)]
pub struct Excerpt {
    width: u32,
    height: u32,
    /// The pixels to compare, those first that tell a wrong place soonest.
    pixels: Vec<(u32, u32, Colour)>,
}

impl Excerpt {
    /// Reads the file of an excerpt. The error says what is wrong with it, as
    /// the rest of a sentence that begins with its name.
    pub fn read(png: &[u8]) -> Result<Self, String> {
        let (min, max) = SIDE;
        if png.len() > MAX_FILE_BYTES {
            return Err(format!("is larger than {} MiB", MAX_FILE_BYTES >> 20));
        }
        let (width, height) = png_size(png).ok_or("is no PNG file")?;
        if width.max(height) > max {
            return Err(format!(
                "is {width}x{height} pixels; an excerpt has at most {max} on a side"
            ));
        }
        if width.min(height) < min {
            return Err(format!(
                "is {width}x{height} pixels; an excerpt has at least {min}x{min}"
            ));
        }
        // Both sides are within the limit above.
        if width * height > MAX_PIXELS {
            return Err(format!(
                "is {width}x{height} pixels; an excerpt has at most {} million",
                MAX_PIXELS >> 20
            ));
        }
        let (width, _, pixels) = decode(png)?;
        let pixels: Vec<_> = (0u32..)
            .zip(pixels)
            .filter(|(_, pixel)| pixel[3] > 0)
            .map(|(i, [r, g, b, _])| (i % width, i / width, [r, g, b]))
            .collect();
        let marks = marks(&pixels);
        if marks < MIN_MARKS {
            let some = match marks {
                0 => "none".to_owned(),
                n => format!("only {n}"),
            };
            return Err(format!(
                "would be found on an empty area: {some} of its pixels stand out from its most \
                 common colour, and {MIN_MARKS} have to; cut a part with something on it"
            ));
        }
        Ok(Excerpt {
            width,
            height,
            pixels: telling_first(&pixels),
        })
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// How many of its pixels are compared: all that are not transparent.
    pub fn compared(&self) -> usize {
        self.pixels.len()
    }

    /// The places where `shot` shows this excerpt, from the top left on, at
    /// most `most`. A look takes milliseconds, but a minute where every place
    /// looks nearly right; `None` as soon as `going`, asked in between, says
    /// no.
    pub fn find_in(
        &self,
        shot: &Shot,
        most: usize,
        going: &mut dyn FnMut() -> bool,
    ) -> Option<Vec<Place>> {
        let may = (self.pixels.len() / ONE_IN).min(MAX_DIFFER);
        let pixels = self.offsets(shot);
        let mut found = Vec::new();
        for (place, at) in self.places(shot) {
            if place.x == 0 && place.y > 0 && !going() {
                return None;
            }
            if differ(shot, at, &pixels, may).is_some() {
                found.push(place);
                if found.len() >= most {
                    break;
                }
            }
        }
        Some(found)
    }

    /// Where `shot` comes closest to this excerpt, as far as `time` lets it
    /// look. Some pixels are compared everywhere, and all of them at the best
    /// places, so a closer place can be missed. `None` if the excerpt is
    /// larger than the screen.
    pub fn closest_in(&self, shot: &Shot, time: Duration) -> Option<Closest> {
        let until = Instant::now() + time;
        let pixels = self.offsets(shot);
        let samples = &pixels[..pixels.len().min(SAMPLES)];
        // The worst of the best places is on top.
        let mut best = BinaryHeap::new();
        for (Place { x, y }, at) in self.places(shot) {
            if x == 0 && y > 0 && Instant::now() >= until {
                break;
            }
            let worst = match best.peek() {
                Some((worst, _, _)) if best.len() >= BEST => *worst,
                _ => usize::MAX,
            };
            if worst == 0 {
                break;
            }
            if let Some(n) = differ(shot, at, samples, worst - 1) {
                best.push((n, y, x));
                if best.len() > BEST {
                    best.pop();
                }
            }
        }
        let mut closest: Option<Closest> = None;
        for (_, y, x) in best.into_sorted_vec() {
            if closest.is_some() && Instant::now() >= until {
                break;
            }
            let at = (y * shot.width + x) as usize;
            let most = closest.map_or(usize::MAX, |c| c.differ);
            if most == 0 {
                break;
            }
            if let Some(differ) = differ(shot, at, &pixels, most - 1) {
                let place = Place { x, y };
                closest = Some(Closest { place, differ });
            }
        }
        closest
    }

    /// Every place where the excerpt fits on the screen, and the index of its
    /// first pixel there.
    fn places(&self, shot: &Shot) -> impl Iterator<Item = (Place, usize)> + use<> {
        let columns = (shot.width + 1).saturating_sub(self.width);
        let rows = (shot.height + 1).saturating_sub(self.height);
        let width = shot.width;
        (0..rows).flat_map(move |y| {
            (0..columns).map(move |x| (Place { x, y }, (y * width + x) as usize))
        })
    }

    /// The pixels to compare, by how far they are from the first one in
    /// `shot`.
    fn offsets(&self, shot: &Shot) -> Vec<(usize, Colour)> {
        (self.pixels.iter())
            .map(|(x, y, colour)| ((y * shot.width + x) as usize, *colour))
            .collect()
    }
}

/// How many of `pixels` differ at `at`; `None` once more than `may` do.
fn differ(shot: &Shot, at: usize, pixels: &[(usize, Colour)], may: usize) -> Option<usize> {
    let mut wrong = 0;
    for (offset, colour) in pixels {
        if !same(shot.pixels[at + offset], *colour) {
            wrong += 1;
            if wrong > may {
                return None;
            }
        }
    }
    Some(wrong)
}

/// How many pixels no area of one colour can have together with the most
/// common one.
fn marks(pixels: &[(u32, u32, Colour)]) -> usize {
    let mut colours: Vec<Colour> = pixels.iter().map(|(_, _, colour)| *colour).collect();
    colours.sort_unstable();
    let common = colours.chunk_by(|a, b| a == b).max_by_key(|run| run.len());
    let Some(common) = common.map(|run| run[0]) else {
        return 0;
    };
    (pixels.iter())
        .filter(|(_, _, colour)| apart(*colour, common))
        .count()
}

/// One pixel of each kind of colour, the rarest kind first, then the next of
/// each, for [`ROUNDS`] rounds; then the rest. On an area of one colour, or
/// of a few, the first pixels differ already, so the search is through with
/// it at once.
fn telling_first(pixels: &[(u32, u32, Colour)]) -> Vec<(u32, u32, Colour)> {
    // Colours of one kind are the same by the rule above.
    let kind = |c: Colour| c.iter().fold(0, |k, v| k << 4 | usize::from(v >> 4));
    let mut count = vec![0u32; 1 << 12];
    for (_, _, colour) in pixels {
        count[kind(*colour)] += 1;
    }
    let mut seen = vec![0u32; count.len()];
    let (mut first, mut rest) = (Vec::new(), Vec::new());
    for i in spread(pixels.len()) {
        let pixel = pixels[i];
        let kind = kind(pixel.2);
        seen[kind] += 1;
        if seen[kind] <= ROUNDS {
            first.push(((seen[kind], count[kind]), pixel));
        } else {
            rest.push(pixel);
        }
    }
    first.sort_by_key(|(rank, _)| *rank);
    let first = first.into_iter().map(|(_, pixel)| pixel);
    first.chain(rest).collect()
}

/// Every number below `n` once, each far from the one before: neighbours
/// tell the same.
fn spread(n: usize) -> impl Iterator<Item = usize> {
    let common = |mut a: usize, mut b: usize| {
        while b > 0 {
            (a, b) = (b, a % b);
        }
        a
    };
    let step = (n * 5 / 8 + 1..).find(|step| common(*step, n) <= 1);
    let step = step.unwrap_or(1);
    (0..n).scan(0, move |at, _| {
        let now = *at;
        *at = (now + step) % n;
        Some(now)
    })
}

/// Width, height, and every pixel as red, green, blue and how solid it is.
fn decode(png: &[u8]) -> Result<(u32, u32, Vec<[u8; 4]>), String> {
    let damaged = |e: png::DecodingError| format!("is damaged: {e}");
    let mut decoder = png::Decoder::new(Cursor::new(png));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().map_err(damaged)?;
    let size = reader.output_buffer_size().ok_or("is too large")?;
    let mut data = vec![0; size];
    let frame = reader.next_frame(&mut data).map_err(damaged)?;
    let data = &data[..frame.buffer_size()];
    let pixels = match frame.color_type {
        png::ColorType::Grayscale => data.iter().map(|g| [*g, *g, *g, 255]).collect(),
        png::ColorType::GrayscaleAlpha => (data
            .as_chunks::<2>()
            .0
            .iter()
            .map(|p| [p[0], p[0], p[0], p[1]]))
        .collect(),
        png::ColorType::Rgb => (data
            .as_chunks::<3>()
            .0
            .iter()
            .map(|p| [p[0], p[1], p[2], 255]))
        .collect(),
        png::ColorType::Rgba => data.as_chunks::<4>().0.to_vec(),
        // The transformation above has turned it into colours.
        png::ColorType::Indexed => return Err("is of an unknown kind".into()),
    };
    Ok((frame.width, frame.height, pixels))
}

#[cfg(test)]
mod tests;

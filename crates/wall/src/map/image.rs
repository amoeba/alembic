//! Draws the pictures that maps are made of, away from the main thread.

use std::sync::Arc;

use gpui::RenderImage;
use image::{Frame, RgbaImage};

use super::{SIDE, Terrain};

const ROAD: u32 = 0xb9a079;
/// How much of a kind of terrain's own color is left. The game's are very bright.
const SATURATION: f32 = 0.5;
const BRIGHTNESS: f32 = 0.72;
/// Below this size, there's no need for a smaller copy.
const SMALLEST: usize = 256;

/// A picture that's transparent where nothing was drawn.
pub struct Picture {
    width: usize,
    height: usize,
    /// From the top left: blue, green, red and alpha, as gpui wants them.
    pixels: Vec<[u8; 4]>,
}

fn opaque(color: u32) -> [u8; 4] {
    let [blue, green, red, _] = color.to_le_bytes();
    [blue, green, red, 0xff]
}

impl Picture {
    pub fn new(width: usize, height: usize) -> Self {
        let (width, height) = (width.max(1), height.max(1));
        Self {
            width,
            height,
            pixels: vec![[0; 4]; width * height],
        }
    }

    #[cfg(test)]
    pub fn at(&self, x: usize, y: usize) -> Option<u32> {
        let [blue, green, red, alpha] = self.pixels[y * self.width + x];
        (alpha != 0).then_some(u32::from_le_bytes([blue, green, red, 0]))
    }

    fn set(&mut self, x: f32, y: f32, color: u32) {
        if x >= 0.0 && y >= 0.0 && x < self.width as f32 && y < self.height as f32 {
            self.pixels[y as usize * self.width + x as usize] = opaque(color);
        }
    }

    pub fn fill(&mut self, corners: &[[f32; 2]], color: u32) {
        let rows = corners.iter().map(|at| at[1]);
        let top = rows.clone().fold(f32::INFINITY, f32::min).max(0.0) as usize;
        let bottom = rows.fold(0.0, f32::max).ceil() as usize;
        let mut edges = Vec::new();
        for y in top..bottom.min(self.height) {
            let middle = y as f32 + 0.5;
            edges.clear();
            let next = corners.iter().cycle().skip(1);
            for (a, b) in corners.iter().zip(next) {
                if (a[1] <= middle) != (b[1] <= middle) {
                    edges.push(a[0] + (middle - a[1]) / (b[1] - a[1]) * (b[0] - a[0]));
                }
            }
            edges.sort_by(f32::total_cmp);
            for edge in edges.chunks_exact(2) {
                // Rounded outward, to leave no gaps between neighbours.
                let to = (edge[1].ceil().max(0.0) as usize).min(self.width);
                let from = (edge[0].max(0.0) as usize).min(to);
                self.pixels[y * self.width + from..y * self.width + to].fill(opaque(color));
            }
        }
    }

    /// Two pixels wide, to still be there in a copy of half the size.
    pub fn line(&mut self, from: [f32; 2], to: [f32; 2], color: u32) {
        let (width, height) = (to[0] - from[0], to[1] - from[1]);
        let steps = width.abs().max(height.abs()).ceil().max(1.0);
        for i in 0..=steps as u32 {
            let along = i as f32 / steps;
            let (x, y) = (from[0] + width * along, from[1] + height * along);
            for (right, down) in [(0.0, 0.0), (-1.0, 0.0), (0.0, -1.0), (-1.0, -1.0)] {
                self.set(x + right, y + down, color);
            }
        }
    }

    /// The land from above, with the sun in the northwest.
    pub fn of_land(terrain: &Terrain) -> Self {
        const ROAD_BITS: u16 = 0x3;
        const WATER: std::ops::RangeInclusive<usize> = 16..=20;
        let colors: Vec<[f32; 3]> = terrain.colors.iter().map(|color| muted(*color)).collect();
        let road = opaque(ROAD);
        let mut picture = Self::new(SIDE, SIDE);
        for (i, pixel) in picture.pixels.iter_mut().enumerate() {
            let (x, y) = (i % SIDE, SIDE - 1 - i / SIDE);
            let height = |x: usize, y: usize| terrain.heights[y * SIDE + x];
            let bits = terrain.kinds[y * SIDE + x];
            let kind = usize::from(bits >> 2 & 0x1f);
            let color = match bits & ROAD_BITS {
                0 => colors.get(kind).copied().unwrap_or_default(),
                _ => [road[0], road[1], road[2]].map(f32::from),
            };
            let last = SIDE - 1;
            let rise = height((x + 1).min(last), y)
                - height(x.saturating_sub(1), y)
                - height(x, (y + 1).min(last))
                + height(x, y.saturating_sub(1));
            let light = match WATER.contains(&kind) {
                true => 1.0,
                false => (1.0 + rise * 0.008).clamp(0.5, 1.4),
            };
            let [blue, green, red] = color.map(|value| (value * light) as u8);
            *pixel = [blue, green, red, 0xff];
        }
        picture
    }

    fn half(&self) -> Self {
        let mut half = Self::new(self.width.div_ceil(2), self.height.div_ceil(2));
        for (i, pixel) in half.pixels.iter_mut().enumerate() {
            let (x, y) = (i % half.width * 2, i / half.width * 2);
            let (right, below) = ((x + 1).min(self.width - 1), (y + 1).min(self.height - 1));
            let from = [(x, y), (right, y), (x, below), (right, below)];
            let from = from.map(|(x, y)| self.pixels[y * self.width + x]);
            let alpha: u32 = from.iter().map(|pixel| u32::from(pixel[3])).sum();
            // Transparent ones have no color to add.
            let mix = |i: usize| {
                let sum = from
                    .iter()
                    .map(|pixel| u32::from(pixel[i]) * u32::from(pixel[3]));
                sum.sum::<u32>().checked_div(alpha).unwrap_or(0) as u8
            };
            *pixel = [mix(0), mix(1), mix(2), (alpha / 4) as u8];
        }
        half
    }

    fn into_image(self) -> Arc<RenderImage> {
        let (width, height) = (self.width as u32, self.height as u32);
        let image = RgbaImage::from_raw(width, height, self.pixels.into_flattened());
        Arc::new(RenderImage::new(vec![Frame::new(
            image.unwrap_or_default(),
        )]))
    }
}

/// Blue, green and red.
fn muted(color: u32) -> [f32; 3] {
    let [blue, green, red, _] = color.to_le_bytes().map(f32::from);
    let gray = 0.3 * red + 0.59 * green + 0.11 * blue;
    [blue, green, red].map(|value| (gray + (value - gray) * SATURATION) * BRIGHTNESS)
}

/// A picture, and smaller copies of it for when it's shown small, where thin lines would
/// otherwise come and go.
pub struct Images(Vec<Arc<RenderImage>>);

impl Images {
    pub fn new(mut picture: Picture) -> Self {
        let mut images = Vec::new();
        while picture.width.max(picture.height) > SMALLEST {
            let half = picture.half();
            images.push(picture.into_image());
            picture = half;
        }
        images.push(picture.into_image());
        Self(images)
    }

    /// The smallest that still has a pixel for each of the screen's, at this many of the
    /// screen's for each of the whole picture's.
    pub fn at_scale(&self, scale: f32) -> Arc<RenderImage> {
        let halves = (1.0 / scale).log2().floor().max(0.0) as usize;
        self.0[halves.min(self.0.len() - 1)].clone()
    }

    pub fn into_all(self) -> Vec<Arc<RenderImage>> {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_copies_are_for_small_scales() {
        let images = Images::new(Picture::new(1000, 600));
        let width = |scale| images.at_scale(scale).size(0).width.0;
        assert_eq!(
            [4.0, 1.0, 0.6, 0.5, 0.01].map(width),
            [1000, 1000, 1000, 500, 250]
        );
    }

    #[test]
    fn halves_keep_colors_at_the_edges() {
        let mut picture = Picture::new(2, 2);
        picture.set(0.0, 0.0, 0x804020);
        let half = picture.half();
        assert_eq!(half.pixels, [[0x20, 0x40, 0x80, 0x3f]]);
    }

    #[test]
    fn land_is_the_right_way_up() {
        let mut terrain = Terrain {
            kinds: vec![0; SIDE * SIDE],
            heights: vec![0.0; SIDE * SIDE],
            colors: vec![0, 0xffffff],
        };
        // The northwest corner.
        terrain.kinds[(SIDE - 1) * SIDE] = 1 << 2;
        let picture = Picture::of_land(&terrain);
        assert_ne!(picture.at(0, 0), Some(0));
        assert_eq!(picture.at(0, SIDE - 1), Some(0));
    }
}

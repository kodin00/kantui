//! Flames on either side of the title.
//!
//! A heat field in the spirit of the PSX Doom fire and aalib's `aafire`: the
//! bottom row burns, and every tick each pixel takes the heat below it, nudged
//! sideways by wind, blended with its neighbours and cooled a little.
//!
//! Heat climbs exactly one pixel per tick, so a pixel `n` rows up only depends
//! on the last `n` ticks. Replaying those from a cold field gives the same
//! picture as a simulation that has been running forever, which keeps the fire
//! a pure function of its size and the tick at a cost that never grows.

use ratatui::style::{Color, Style};

/// Colour stops from cold to white-hot. The first is the app's background.
const STOPS: [(f32, [f32; 3]); 8] = [
    (0.00, [0.0, 0.0, 0.0]),
    (0.12, [38.0, 6.0, 4.0]),
    (0.28, [104.0, 16.0, 8.0]),
    (0.44, [176.0, 40.0, 12.0]),
    (0.60, [222.0, 88.0, 20.0]),
    (0.76, [242.0, 146.0, 42.0]),
    (0.90, [250.0, 200.0, 96.0]),
    (1.00, [255.0, 236.0, 178.0]),
];

/// Few enough shades that neighbours often match, which keeps redraws small.
const SHADES: usize = 40;

/// `rows` lines of `width` styled half-block cells. Fires with different seeds
/// burn independently.
pub fn flames(width: usize, rows: usize, tick: u64, seed: u64) -> Vec<Vec<(char, Style)>> {
    let height = rows * 2;
    let heat = simulate(width, height, tick, seed);
    let palette: [Color; SHADES] =
        std::array::from_fn(|shade| color(shade as f32 / (SHADES - 1) as f32));
    let shade = |x: usize, y: usize| {
        let heat = heat[(height - 1 - y) * width + x];
        (heat.clamp(0.0, 1.0) * (SHADES - 1) as f32).round() as usize
    };
    (0..rows)
        .map(|row| {
            (0..width)
                .map(|x| match (shade(x, row * 2), shade(x, row * 2 + 1)) {
                    (0, 0) => (' ', Style::default()),
                    (top, 0) => ('▀', Style::default().fg(palette[top])),
                    (0, bottom) => ('▄', Style::default().fg(palette[bottom])),
                    (top, bottom) => ('▀', Style::default().fg(palette[top]).bg(palette[bottom])),
                })
                .collect()
        })
        .collect()
}

fn color(heat: f32) -> Color {
    let upper = STOPS
        .iter()
        .position(|(at, _)| *at >= heat)
        .unwrap_or(STOPS.len() - 1)
        .max(1);
    let ((from, low), (to, high)) = (STOPS[upper - 1], STOPS[upper]);
    let t = (heat - from) / (to - from);
    let mix = |channel: usize| (low[channel] + (high[channel] - low[channel]) * t) as u8;
    Color::Rgb(mix(0), mix(1), mix(2))
}

/// The heat field at `tick`, row 0 being the burning bottom row.
fn simulate(width: usize, height: usize, tick: u64, seed: u64) -> Vec<f32> {
    let mut heat = vec![0.0f32; width * height];
    if width == 0 {
        return heat;
    }
    // Low fires cool faster per pixel, so the tips stay inside any height.
    let cooling = 1.0 / (height as f32 + 2.0);
    for age in 0..height {
        let step = tick.wrapping_add(age as u64);
        // Rows above `age` cannot have caught fire yet, and what they hold now
        // would have left the field by the last step anyway.
        for y in (1..=age).rev() {
            let (below, above) = heat.split_at_mut(y * width);
            let below = &below[(y - 1) * width..];
            let row_key = hash(seed ^ hash(step) ^ (y as u64) << 40);
            let gust = noise((y as u64, 17), (step, 23), seed ^ 0x9d) * 2.0 - 1.0;
            for (x, cell) in above[..width].iter_mut().enumerate() {
                let random = hash(row_key ^ x as u64);
                let jitter = unit(random) * 2.0 - 1.0;
                let wind = (gust * 0.6 + jitter * 0.9).round() as isize;
                // Air beyond the sides is cold, so flames narrow as they rise.
                let at = |dx: isize| {
                    let from = x.checked_add_signed(dx);
                    from.and_then(|x| below.get(x)).copied().unwrap_or(0.0)
                };
                let blended = at(wind) * 0.8 + (at(wind - 1) + at(wind + 1)) * 0.1;
                *cell = (blended - cooling * 2.0 * unit(random >> 24)).max(0.0);
            }
        }
        for (x, cell) in heat[..width].iter_mut().enumerate() {
            *cell = fuel(x, step, seed);
        }
    }
    heat
}

/// Heat fed into the bottom row: broad beds that wander slowly with quicker,
/// narrower tongues on top.
fn fuel(x: usize, step: u64, seed: u64) -> f32 {
    let bed = noise((x as u64, 13), (step, 31), seed ^ 0x51);
    let tongue = noise((x as u64, 5), (step, 9), seed ^ 0xa7);
    0.25 + bed * 0.45 + tongue * 0.65
}

/// Smooth value noise in 0..1. Each axis is a position and the distance between
/// lattice points; integers keep it exact however long the app has been open.
fn noise((x, x_scale): (u64, u64), (t, t_scale): (u64, u64), seed: u64) -> f32 {
    let ease = |position: u64, scale: u64| {
        let t = (position % scale) as f32 / scale as f32;
        t * t * (3.0 - 2.0 * t)
    };
    let row = |t: u64| {
        let key = hash(seed ^ hash(t));
        let corner = |x: u64| unit(hash(key ^ x));
        let left = corner(x / x_scale);
        left + (corner(x / x_scale + 1) - left) * ease(x, x_scale)
    };
    let now = row(t / t_scale);
    now + (row(t / t_scale + 1) - now) * ease(t, t_scale)
}

/// SplitMix64's finaliser.
fn hash(value: u64) -> u64 {
    let mut z = value.wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// The low 24 bits as a fraction in 0..1.
fn unit(random: u64) -> f32 {
    (random & 0xff_ffff) as f32 / 0x100_0000 as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mean(values: &[f32]) -> f32 {
        values.iter().sum::<f32>() / values.len() as f32
    }

    #[test]
    fn same_tick_same_fire() {
        assert_eq!(flames(30, 13, 77, 1), flames(30, 13, 77, 1));
        assert_ne!(flames(30, 13, 77, 1), flames(30, 13, 78, 1));
        assert_ne!(flames(30, 13, 77, 1), flames(30, 13, 77, 2));
    }

    #[test]
    fn consecutive_ticks_are_one_step_apart() {
        let change = |from: u64, to: u64| {
            let (from, to) = (simulate(60, 26, from, 1), simulate(60, 26, to, 1));
            let moved: Vec<f32> = from.iter().zip(&to).map(|(a, b)| (a - b).abs()).collect();
            mean(&moved)
        };
        for tick in [0, 500, u32::MAX as u64 * 9] {
            let step = change(tick, tick + 1);
            assert!(step > 0.0);
            assert!(step * 2.0 < change(tick, tick + 200));
        }
    }

    #[test]
    fn burns_from_the_bottom_up() {
        for tick in (0..400).step_by(20) {
            let heat = simulate(40, 26, tick, 1);
            let third = heat.len() / 3;
            let (bottom, top) = (mean(&heat[..third]), mean(&heat[heat.len() - third..]));
            assert!(bottom > top * 2.0, "tick {tick}: {bottom} vs {top}");
        }
    }

    #[test]
    fn any_size_is_filled_exactly() {
        for (width, rows) in [(0, 0), (0, 5), (5, 0), (1, 1), (1, 13), (2, 1), (31, 11)] {
            for tick in [0, u64::MAX] {
                let fire = flames(width, rows, tick, 1);
                assert_eq!(fire.len(), rows);
                assert!(fire.iter().all(|row| row.len() == width));
            }
        }
    }
}

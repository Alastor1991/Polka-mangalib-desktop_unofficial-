//! Цвет обложки и палитра окна. Оттенок и насыщенность считаем в OKLCH.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

pub const DEFAULT_SEED: Rgb = Rgb { r: 194, g: 65, b: 45 };

#[derive(Debug, Clone, Copy)]
pub struct Scheme {
    pub primary: Rgb,
    pub on_primary: Rgb,
    pub primary_container: Rgb,
    pub on_primary_container: Rgb,
    pub secondary_container: Rgb,
    pub on_secondary_container: Rgb,
    pub tertiary: Rgb,
    pub on_tertiary: Rgb,
    pub surface: Rgb,
    pub surface_container_low: Rgb,
    pub surface_container: Rgb,
    pub surface_container_high: Rgb,
    pub surface_container_highest: Rgb,
    pub on_surface: Rgb,
    pub on_surface_variant: Rgb,
    pub outline: Rgb,
    pub outline_variant: Rgb,
}

#[derive(Clone, Copy)]
struct Oklch {
    l: f64,
    c: f64,
    h: f64,
}

fn linear(channel: u8) -> f64 {
    let v = f64::from(channel) / 255.0;
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

impl Oklch {
    fn from_rgb(rgb: Rgb) -> Self {
        let [r, g, b] = [rgb.r, rgb.g, rgb.b].map(linear);
        let l = (0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b).cbrt();
        let m = (0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b).cbrt();
        let s = (0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b).cbrt();
        let a = 1.9779984951 * l - 2.4285922050 * m + 0.4505937099 * s;
        let b = 0.0259040371 * l + 0.7827717662 * m - 0.8086757660 * s;
        Self {
            l: 0.2104542553 * l + 0.7936177850 * m - 0.0040720468 * s,
            c: a.hypot(b),
            h: b.atan2(a).to_degrees().rem_euclid(360.0),
        }
    }

    fn linear_rgb(self, chroma: f64) -> [f64; 3] {
        let (sin, cos) = self.h.to_radians().sin_cos();
        let (a, b) = (chroma * cos, chroma * sin);
        let l = (self.l + 0.3963377774 * a + 0.2158037573 * b).powi(3);
        let m = (self.l - 0.1055613458 * a - 0.0638541728 * b).powi(3);
        let s = (self.l - 0.0894841775 * a - 1.2914855480 * b).powi(3);
        [
            4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s,
            -1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s,
            -0.0041960863 * l - 0.7034186147 * m + 1.7076147010 * s,
        ]
    }

    fn rgb(self) -> Rgb {
        let in_gamut = |channels: &[f64; 3]| channels.iter().all(|v| (0.0..=1.0).contains(v));
        let mut channels = self.linear_rgb(self.c);
        if !in_gamut(&channels) {
            // Ищем самую насыщенную краску, которую экран покажет при этой светлоте.
            let (mut low, mut high) = (0.0, self.c);
            for _ in 0..20 {
                let mid = (low + high) / 2.0;
                if in_gamut(&self.linear_rgb(mid)) {
                    low = mid;
                } else {
                    high = mid;
                }
            }
            channels = self.linear_rgb(low);
        }
        let [r, g, b] = channels.map(|v| {
            let encoded = if v <= 0.0031308 {
                12.92 * v
            } else {
                1.055 * v.powf(1.0 / 2.4) - 0.055
            };
            (encoded * 255.0).round() as u8
        });
        Rgb { r, g, b }
    }
}

#[derive(Default, Copy, Clone)]
struct Samples {
    sums: [u32; 3],
    count: u32,
    weight: f64,
}

impl Samples {
    fn add(&mut self, rgb: Rgb) {
        for (sum, v) in self.sums.iter_mut().zip([rgb.r, rgb.g, rgb.b]) {
            *sum += u32::from(v);
        }
        self.count += 1;
    }

    fn mean(self) -> Rgb {
        let [r, g, b] = self.sums.map(|sum| ((sum + self.count / 2) / self.count) as u8);
        Rgb { r, g, b }
    }
}

pub fn seed_from_rgba(rgba: &[u8], width: u32, height: u32) -> Rgb {
    let count = (u64::from(width) * u64::from(height)).min((rgba.len() / 4) as u64) as usize;
    let mut bins = [Samples::default(); 36];
    let mut all = Samples::default();
    for p in rgba
        .as_chunks::<4>()
        .0
        .iter()
        .take(count)
        .step_by(count.div_ceil(4000).max(1))
    {
        if p[3] == 0 {
            continue;
        }
        let rgb = Rgb {
            r: p[0],
            g: p[1],
            b: p[2],
        };
        all.add(rgb);
        let Oklch { l, c, h } = Oklch::from_rgb(rgb);
        if (0.15..=0.95).contains(&l) && c >= 0.03 {
            let bin = &mut bins[(h / 10.0) as usize % 36];
            bin.add(rgb);
            bin.weight += c * (1.0 - (l - 0.6).abs());
        }
    }
    if let Some(bin) = bins
        .iter()
        .filter(|b| b.count > 0)
        .max_by(|a, b| a.weight.total_cmp(&b.weight))
    {
        return bin.mean();
    }
    if all.count == 0 {
        return DEFAULT_SEED;
    }
    let mut neutral = Oklch::from_rgb(all.mean());
    neutral.c = neutral.c.min(0.02);
    neutral.rgb()
}

pub fn scheme(seed: Rgb, dark: bool) -> Scheme {
    let seed = Oklch::from_rgb(seed);
    let c = seed.c.clamp(0.04, 0.16);
    let role = |night, day, chroma, angle| {
        Oklch {
            l: if dark { night } else { day },
            c: chroma,
            h: seed.h + angle,
        }
        .rgb()
    };
    let tone = |night, day, chroma| role(night, day, chroma, 0.0);
    Scheme {
        primary: tone(0.80, 0.44, c.min(0.12)),
        on_primary: tone(0.30, 0.98, c.min(0.08)),
        primary_container: tone(0.38, 0.90, c.min(0.10)),
        on_primary_container: tone(0.92, 0.24, c.min(0.06)),
        secondary_container: tone(0.34, 0.89, 0.05),
        on_secondary_container: tone(0.92, 0.24, 0.04),
        tertiary: role(0.82, 0.43, 0.10, 60.0),
        on_tertiary: role(0.30, 0.98, 0.06, 60.0),
        surface: tone(0.16, 0.98, 0.02),
        surface_container_low: tone(0.19, 0.96, 0.02),
        surface_container: tone(0.22, 0.94, 0.02),
        surface_container_high: tone(0.26, 0.91, 0.02),
        surface_container_highest: tone(0.30, 0.88, 0.02),
        on_surface: tone(0.93, 0.18, 0.015),
        on_surface_variant: tone(0.82, 0.40, 0.04),
        outline: tone(0.64, 0.48, 0.03),
        outline_variant: tone(0.38, 0.77, 0.03),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEEDS: [Rgb; 7] = [
        Rgb { r: 255, g: 0, b: 0 },
        Rgb { r: 0, g: 0, b: 255 },
        Rgb { r: 0, g: 255, b: 0 },
        Rgb { r: 255, g: 255, b: 0 },
        Rgb { r: 128, g: 128, b: 128 },
        Rgb { r: 10, g: 10, b: 10 },
        Rgb { r: 245, g: 245, b: 245 },
    ];

    #[test]
    fn srgb_round_trip() {
        for rgb in SEEDS.into_iter().chain([DEFAULT_SEED]) {
            let back = Oklch::from_rgb(rgb).rgb();
            assert!(
                back.r.abs_diff(rgb.r) <= 1 && back.g.abs_diff(rgb.g) <= 1 && back.b.abs_diff(rgb.b) <= 1,
                "{rgb:?} -> {back:?}"
            );
        }
    }

    #[test]
    fn contrast_for_both_schemes() {
        let luminance = |v: Rgb| 0.2126 * linear(v.r) + 0.7152 * linear(v.g) + 0.0722 * linear(v.b);
        for seed in SEEDS {
            for dark in [true, false] {
                let s = scheme(seed, dark);
                for (fg, bg, minimum) in [
                    (s.on_surface, s.surface, 7.0),
                    (s.on_surface_variant, s.surface_container, 4.5),
                    (s.on_primary, s.primary, 4.5),
                    (s.on_primary_container, s.primary_container, 4.5),
                    (s.on_tertiary, s.tertiary, 4.5),
                ] {
                    let (a, b) = (luminance(fg), luminance(bg));
                    let ratio = (a.max(b) + 0.05) / (a.min(b) + 0.05);
                    assert!(ratio >= minimum, "{seed:?}, dark={dark}, {fg:?}/{bg:?}: {ratio}");
                }
            }
        }
    }

    #[test]
    fn red_and_gray_covers() {
        let mut rgba = [128, 128, 128, 255].repeat(7);
        let gray = seed_from_rgba(&rgba, 7, 1);
        assert_eq!(gray, SEEDS[4]);
        assert!(Oklch::from_rgb(gray).c <= 0.02);
        rgba.extend([255, 0, 0, 255].repeat(3));
        assert_eq!(seed_from_rgba(&rgba, 10, 1), SEEDS[0]);
    }
}

//! Exact constants and pixel math ported from `backend/src/utils/photoEditMath.js`.

pub const G0: f64 = 0.1845;
pub const RAW_BASELINE_EV: f64 = 0.7;
pub const MIN_LEVEL: f64 = 1.0 / 65536.0; // 2 ** -16
pub const LUMA: [f64; 3] = [0.2126, 0.7152, 0.0722];
pub const LEVEL_SCALE: f64 = 1024.0;

// TUNING constants (exact match to photoEditMath.TUNING)
pub const SRGB_CUT: f64 = 0.04045;
pub const SRGB_SLOPE: f64 = 12.92;
pub const SRGB_OFFSET: f64 = 0.055;
pub const SRGB_GAMMA: f64 = 2.4;
pub const SRGB_LINEAR_CUT: f64 = 0.0031308;

pub const LOCAL_LIMIT: f64 = 0.7;
pub const ZONE_LOCAL: f64 = 0.7;

pub const CLARITY_GAIN: f64 = 1.6;
pub const CLARITY_SOFTEN: f64 = 0.6;
pub const CLARITY_CORE: f64 = 0.05;
pub const SHARPEN_GAIN: f64 = 1.2;
pub const SHARPEN_LIMIT: f64 = 0.25;
pub const SHARPEN_CORE: f64 = 0.02;

pub const DETAIL_SHADOW_GATE: [f64; 2] = [-11.0, -8.0];
pub const DETAIL_WHITE_GATE: [f64; 2] = [0.9, 1.0];

pub const ZONE_GAIN: f64 = 1.5;
pub const HIGHLIGHT_ZONE: [f64; 2] = [0.0, 3.0];
pub const HIGHLIGHT_TAPER: f64 = 1.0;
pub const SHADOW_ZONE: [f64; 2] = [-5.0, 0.0];
pub const SHADOW_FLOOR: [f64; 2] = [-12.0, -8.5];

pub const CONTRAST_GAIN: f64 = 0.5;

pub const WHITES_WINDOW: f64 = 3.0;
pub const BLACKS_GAIN: f64 = 1.5;
pub const BLACKS_WINDOW: f64 = 4.0;
pub const BLACKS_LIFT: f64 = 0.02;
pub const BLACK_RANGE: f64 = 10.0;

pub const VIBRANCE_SKIN: f64 = 0.5;
pub const VIBRANCE_FADE: [f64; 2] = [0.05, 0.75];
pub const SKIN_HUE: f64 = 25.0;
pub const SKIN_WIDTH: f64 = 15.0;

pub const SHOULDER_KNEE: f64 = 0.8;

pub const TEMPERATURE_MIRED: f64 = 1.1;
pub const TINT_DUV: f64 = 0.0003;
pub const MIRED_RANGE: [f64; 2] = [40.0, 600.0];

pub const AUTO_CLIP_LEVEL: f64 = 0.999;

const SRGB_TO_XYZ: [f64; 9] = [
    0.4124564, 0.3575761, 0.1804375, 0.2126729, 0.7151522, 0.0721750, 0.0193339, 0.1191920,
    0.9503041,
];
const BRADFORD: [f64; 9] = [
    0.8951, 0.2664, -0.1614, -0.7502, 1.7135, 0.0367, 0.0389, -0.0685, 1.0296,
];

/// Exact ECMA-262 `Math.round(x)`: rounds half toward +Infinity.
#[inline]
pub fn js_round(x: f64) -> f64 {
    if !x.is_finite() {
        return x;
    }
    let f = x.floor();
    if x - f >= 0.5 {
        f + 1.0
    } else {
        f
    }
}

#[inline]
pub fn clamp01(v: f64) -> f64 {
    v.clamp(0.0, 1.0)
}

#[inline]
pub fn srgb_to_linear(c: f64) -> f64 {
    if c <= SRGB_CUT {
        c / SRGB_SLOPE
    } else {
        ((c + SRGB_OFFSET) / (1.0 + SRGB_OFFSET)).powf(SRGB_GAMMA)
    }
}

#[inline]
pub fn linear_to_srgb(l: f64) -> f64 {
    if l <= SRGB_LINEAR_CUT {
        SRGB_SLOPE * l
    } else {
        (1.0 + SRGB_OFFSET) * l.powf(1.0 / SRGB_GAMMA) - SRGB_OFFSET
    }
}

#[inline]
pub fn smoothstep(a: f64, b: f64, x: f64) -> f64 {
    let t = clamp01((x - a) / (b - a));
    t * t * (3.0 - 2.0 * t)
}

#[inline]
pub fn luminance(r: f64, g: f64, b: f64) -> f64 {
    LUMA[0] * r + LUMA[1] * g + LUMA[2] * b
}

/// Exact match to JS `Math.log2(Math.max(y, MIN_LEVEL))`.
#[inline]
pub fn level_of(y: f64) -> f64 {
    if y.is_nan() {
        f64::NAN
    } else if y > MIN_LEVEL {
        y.log2()
    } else {
        -16.0 // log2(2^-16)
    }
}

#[inline]
pub fn quant_level(y: f64) -> i16 {
    let rounded = js_round(level_of(y) * LEVEL_SCALE);
    if rounded <= -32768.0 {
        -32768
    } else if rounded >= 32767.0 {
        32767
    } else {
        rounded as i16
    }
}

#[inline]
fn limiter(d: f64, s: f64) -> f64 {
    let r = d / s;
    d / (1.0 + r * r)
}

#[inline]
fn coring(d: f64, t: f64) -> f64 {
    let d2 = d * d;
    d2 / (d2 + t * t)
}

#[inline]
fn multiply3(a: [f64; 9], b: [f64; 9]) -> [f64; 9] {
    let mut out = [0.0; 9];
    for r in 0..3 {
        for c in 0..3 {
            out[r * 3 + c] =
                a[r * 3] * b[c] + a[r * 3 + 1] * b[3 + c] + a[r * 3 + 2] * b[6 + c];
        }
    }
    out
}

#[inline]
fn invert3(m: [f64; 9]) -> [f64; 9] {
    let [a, b, c, d, e, f, g, h, i] = m;
    let ca = e * i - f * h;
    let cb = -(d * i - f * g);
    let cc = d * h - e * g;
    let det = a * ca + b * cb + c * cc;
    [
        ca / det,
        -(b * i - c * h) / det,
        (b * f - c * e) / det,
        cb / det,
        (a * i - c * g) / det,
        -(a * f - c * d) / det,
        cc / det,
        -(a * h - b * g) / det,
        (a * e - b * d) / det,
    ]
}

#[inline]
fn apply3(m: [f64; 9], v: [f64; 3]) -> [f64; 3] {
    [
        m[0] * v[0] + m[1] * v[1] + m[2] * v[2],
        m[3] * v[0] + m[4] * v[1] + m[5] * v[2],
        m[6] * v[0] + m[7] * v[1] + m[8] * v[2],
    ]
}

fn planckian_xy(kelvin: f64) -> [f64; 2] {
    let t = kelvin.clamp(1667.0, 25000.0);
    let t2 = t * t;
    let t3 = t2 * t;
    let x = if t <= 4000.0 {
        -0.2661239e9 / t3 - 0.2343589e6 / t2 + 0.8776956e3 / t + 0.179910
    } else {
        -3.0258469e9 / t3 + 2.1070379e6 / t2 + 0.2226347e3 / t + 0.240390
    };
    let x2 = x * x;
    let x3 = x2 * x;
    let y = if t <= 2222.0 {
        -1.1063814 * x3 - 1.34811020 * x2 + 2.18555832 * x - 0.20219683
    } else if t <= 4000.0 {
        -0.9549476 * x3 - 1.37418593 * x2 + 2.09137015 * x - 0.16748867
    } else {
        3.0817580 * x3 - 5.87338670 * x2 + 3.75112997 * x - 0.37001483
    };
    [x, y]
}

#[inline]
fn to_uv([x, y]: [f64; 2]) -> [f64; 2] {
    let denom = -2.0 * x + 12.0 * y + 3.0;
    [4.0 * x / denom, 6.0 * y / denom]
}

#[inline]
fn to_xy([u, v]: [f64; 2]) -> [f64; 2] {
    let denom = 2.0 * u - 8.0 * v + 4.0;
    [3.0 * u / denom, 2.0 * v / denom]
}

fn light_xy(mired: f64, duv: f64) -> [f64; 2] {
    let uv = to_uv(planckian_xy(1e6 / mired));
    if duv == 0.0 {
        return to_xy(uv);
    }
    let a = to_uv(planckian_xy(1e6 / (mired - 1.0)));
    let b = to_uv(planckian_xy(1e6 / (mired + 1.0)));
    let mut nu = -(b[1] - a[1]);
    let mut nv = b[0] - a[0];
    if nv < 0.0 {
        nu = -nu;
        nv = -nv;
    }
    let len = nu.hypot(nv);
    to_xy([uv[0] + duv * nu / len, uv[1] + duv * nv / len])
}

pub fn white_balance_matrix(temperature: f64, tint: f64) -> [f64; 9] {
    if temperature == 0.0 && tint == 0.0 {
        return [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];
    }
    let reference = 1e6 / 6504.0;
    let mired = (reference - TEMPERATURE_MIRED * temperature).clamp(MIRED_RANGE[0], MIRED_RANGE[1]);
    let cone = |xy: [f64; 2]| apply3(BRADFORD, [xy[0] / xy[1], 1.0, (1.0 - xy[0] - xy[1]) / xy[1]]);
    let from = cone(light_xy(mired, TINT_DUV * tint));
    let to = cone(light_xy(reference, 0.0));
    let scale = [
        to[0] / from[0],
        0.0,
        0.0,
        0.0,
        to[1] / from[1],
        0.0,
        0.0,
        0.0,
        to[2] / from[2],
    ];
    let xyz_to_srgb = invert3(SRGB_TO_XYZ);
    let bradford_inv = invert3(BRADFORD);
    let m = multiply3(
        xyz_to_srgb,
        multiply3(bradford_inv, multiply3(scale, multiply3(BRADFORD, SRGB_TO_XYZ))),
    );
    let white = apply3(m, [1.0, 1.0, 1.0]);
    let norm = luminance(white[0], white[1], white[2]);
    m.map(|v| v / norm)
}

#[derive(Clone, Copy, Debug)]
pub struct Sigmoid {
    pub n: f64,
    pub phi: f64,
    pub e: f64,
}

pub fn fit_sigmoid(contrast: f64, black: f64) -> Sigmoid {
    let ratio = (G0 * (1.0 - black)) / (black * (1.0 - G0));
    let fit = |n: f64| {
        let phi = G0 / (ratio.powf(1.0 / n) - 1.0);
        let e = (G0 + phi).powf(n) * (1.0 - G0) / G0;
        Sigmoid { n, phi, e }
    };
    let first = fit(contrast);
    fit(contrast * (G0 + first.phi) / G0)
}

#[inline]
pub fn sigmoid(x: f64, s: Sigmoid) -> f64 {
    let clamped = if x > 0.0 { x } else { 0.0 };
    let p = (clamped + s.phi).powf(s.n);
    p / (p + s.e)
}

#[inline]
pub fn detail_sigmas(source_short_side: f64, out_per_source: f64) -> (f64, f64) {
    ((0.015 * source_short_side * out_per_source).max(1.0), 1.0)
}

#[derive(Clone, Copy, Debug, Default)]
pub struct EditParams {
    pub exposure: f64,
    pub temperature: f64,
    pub tint: f64,
    pub contrast: f64,
    pub highlights: f64,
    pub shadows: f64,
    pub whites: f64,
    pub blacks: f64,
    pub saturation: f64,
    pub vibrance: f64,
    pub clarity: f64,
    pub sharpen: f64,
    pub bw: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct PreparedEdit {
    pub linear: bool,
    pub baseline: f64,
    pub matrix: [f64; 9],
    pub clarity: f64,
    pub sharpen: f64,
    pub shadows: f64,
    pub highlights: f64,
    pub gamma: f64,
    pub whites: f64,
    pub blacks: f64,
    pub saturation: f64,
    pub vibrance: f64,
    pub bw: bool,
    pub white_level: f64,
    pub black_level: f64,
    pub white_zone: f64,
    pub white_light: f64,
    pub lift: f64,
    pub shoulder: f64,
    pub shoulder_colour: f64,
    pub log_g0: f64,
    pub raw_sigmoid: Sigmoid,
}

impl PreparedEdit {
    #[inline]
    pub fn uses_detail(&self) -> bool {
        self.clarity != 0.0
            || self.sharpen != 0.0
            || self.shadows != 0.0
            || self.highlights != 0.0
            || self.whites != 0.0
            || self.blacks != 0.0
    }
}

#[inline]
fn contrast_luminance(gamma: f64, y: f64) -> f64 {
    if gamma == 1.0 || y <= 0.0 {
        y
    } else {
        G0 * (y / G0).powf(gamma)
    }
}

pub fn prepare(params: &EditParams, linear: bool, exposure_bias: f64) -> PreparedEdit {
    let exposure = 2.0_f64.powf(params.exposure);
    let matrix = white_balance_matrix(params.temperature, params.tint).map(|v| v * exposure);
    let baseline = if linear {
        2.0_f64.powf(RAW_BASELINE_EV + exposure_bias)
    } else {
        1.0
    };
    let gamma = 2.0_f64.powf(CONTRAST_GAIN * params.contrast / 100.0);
    let blacks = params.blacks / 100.0;
    let log_g0 = G0.log2();

    let mut prep = PreparedEdit {
        linear,
        baseline,
        matrix,
        clarity: params.clarity / 100.0,
        sharpen: params.sharpen / 100.0,
        shadows: params.shadows / 100.0,
        highlights: params.highlights / 100.0,
        gamma,
        whites: params.whites / 100.0,
        blacks,
        saturation: params.saturation / 100.0,
        vibrance: params.vibrance / 100.0,
        bw: params.bw,
        white_level: 0.0,
        black_level: 0.0,
        white_zone: 0.0,
        white_light: 1.0,
        lift: 0.0,
        shoulder: 1.0,
        shoulder_colour: 1.0,
        log_g0,
        raw_sigmoid: fit_sigmoid(1.5, 0.000152),
    };

    let white_in = prep.baseline;
    let white = apply3(matrix, [white_in, white_in, white_in]);
    let white_luminance = luminance(white[0], white[1], white[2]);
    prep.white_zone = level_of(white_luminance) - log_g0;
    prep.white_level = level_of(contrast_luminance(prep.gamma, white_luminance));
    prep.black_level = prep.white_level - BLACK_RANGE;
    prep.white_light = 2.0_f64.powf(prep.white_level);
    prep.lift = if prep.blacks > 0.0 {
        (BLACKS_LIFT * prep.blacks).min(0.5 * prep.white_light)
    } else {
        0.0
    };

    if !linear {
        let peak = |probe: [f64; 3]| {
            let [r, g, b] = scene_pixel(&prep, probe[0], probe[1], probe[2], 0.0, 0.0);
            r.max(g).max(b)
        };
        let shoulder = 1.0_f64.max(peak([1.0, 1.0, 1.0]));
        let mut sc = shoulder;
        for probe in [
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.0, 1.0],
            [1.0, 1.0, 0.0],
            [1.0, 0.0, 1.0],
            [0.0, 1.0, 1.0],
        ] {
            sc = sc.max(peak(probe));
        }
        prep.shoulder = shoulder;
        prep.shoulder_colour = sc;
    }

    prep
}

#[inline]
fn skin_weight(r: f64, g: f64, b: f64) -> f64 {
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    if max <= min {
        return 0.0;
    }
    let d = max - min;
    let mut hue = if max == r {
        ((g - b) / d) % 6.0
    } else if max == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    hue *= 60.0;
    if hue < 0.0 {
        hue += 360.0;
    }
    let diff = (hue - SKIN_HUE).abs();
    let away = diff.min(360.0 - diff);
    let norm = away / SKIN_WIDTH;
    (-(norm * norm)).exp()
}

#[inline]
pub fn scene_pixel(
    prep: &PreparedEdit,
    r0: f64,
    g0: f64,
    b0: f64,
    dc: f64,
    ds: f64,
) -> [f64; 3] {
    let m = &prep.matrix;
    let mut r = m[0] * r0 + m[1] * g0 + m[2] * b0;
    let mut g = m[3] * r0 + m[4] * g0 + m[5] * b0;
    let mut b = m[6] * r0 + m[7] * g0 + m[8] * b0;

    let mut y = luminance(r, g, b);
    let level = level_of(y);
    let local = limiter(dc, LOCAL_LIMIT);

    // Detail and tonal zones, one gain.
    let mut detail = 0.0;
    if prep.clarity != 0.0 || prep.sharpen != 0.0 {
        let gate = smoothstep(DETAIL_SHADOW_GATE[0], DETAIL_SHADOW_GATE[1], level)
            * if prep.linear {
                1.0
            } else {
                1.0 - smoothstep(DETAIL_WHITE_GATE[0], DETAIL_WHITE_GATE[1], y)
            };
        if prep.clarity > 0.0 {
            detail += CLARITY_GAIN * prep.clarity * local * coring(dc, CLARITY_CORE) * gate;
        } else if prep.clarity < 0.0 {
            detail += CLARITY_SOFTEN * prep.clarity * dc;
        }
        if prep.sharpen != 0.0 {
            detail += SHARPEN_GAIN
                * prep.sharpen
                * limiter(ds, SHARPEN_LIMIT)
                * coring(ds, SHARPEN_CORE)
                * gate;
        }
        detail /= 1.0 + detail.abs();
    }

    let zone = level - ZONE_LOCAL * local - prep.log_g0;
    let mut shift = detail;
    if prep.highlights != 0.0 {
        let mut weight = smoothstep(HIGHLIGHT_ZONE[0], HIGHLIGHT_ZONE[1], zone);
        if prep.highlights < 0.0 && !prep.linear {
            weight *= 1.0 - smoothstep(prep.white_zone - HIGHLIGHT_TAPER, prep.white_zone, zone);
        }
        shift += ZONE_GAIN * prep.highlights * weight;
    }
    if prep.shadows != 0.0 {
        let floor_w = if prep.shadows > 0.0 {
            smoothstep(SHADOW_FLOOR[0], SHADOW_FLOOR[1], zone)
        } else {
            1.0
        };
        shift += ZONE_GAIN
            * prep.shadows
            * (1.0 - smoothstep(SHADOW_ZONE[0], SHADOW_ZONE[1], zone))
            * floor_w;
    }
    if shift != 0.0 {
        let gain = 2.0_f64.powf(shift);
        r *= gain;
        g *= gain;
        b *= gain;
    }

    // Contrast around middle grey.
    if prep.gamma != 1.0 {
        y = luminance(r, g, b);
        if y > 0.0 {
            let gain = (G0 * (y / G0).powf(prep.gamma)) / y;
            r *= gain;
            g *= gain;
            b *= gain;
        }
    }

    // Whites and blacks.
    if prep.whites != 0.0 || prep.blacks != 0.0 {
        let end = level_of(luminance(r, g, b)) - ZONE_LOCAL * local;
        let mut ends = prep.whites * smoothstep(prep.white_level - WHITES_WINDOW, prep.white_level, end);
        if prep.blacks < 0.0 {
            ends += BLACKS_GAIN
                * prep.blacks
                * (1.0 - smoothstep(prep.black_level, prep.black_level + BLACKS_WINDOW, end));
        }
        if ends != 0.0 {
            let gain = 2.0_f64.powf(ends);
            r *= gain;
            g *= gain;
            b *= gain;
        }
        if prep.lift != 0.0 {
            let raise = prep.lift * (1.0 - luminance(r, g, b) / prep.white_light).max(0.0);
            r += raise;
            g += raise;
            b += raise;
        }
    }

    // Colour: chroma scaled around luminance, never below zero.
    y = luminance(r, g, b);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let mut k = 1.0 + prep.saturation;
    if prep.vibrance > 0.0 {
        let chroma = (max - min) / max.max(1e-6);
        k *= 1.0 + prep.vibrance * (1.0 - chroma) * (1.0 - chroma) * (1.0 - VIBRANCE_SKIN * skin_weight(r, g, b));
    } else if prep.vibrance < 0.0 {
        let chroma = (max - min) / max.max(1e-6);
        k *= 1.0 + prep.vibrance * smoothstep(VIBRANCE_FADE[0], VIBRANCE_FADE[1], chroma);
    }
    if min < 0.0 && y > 0.0 {
        k = k.min(y / (y - min));
    }
    if k != 1.0 {
        r = y + k * (r - y);
        g = y + k * (g - y);
        b = y + k * (b - y);
    }
    if prep.bw {
        let l = luminance(r, g, b);
        r = l;
        g = l;
        b = l;
    }
    [r, g, b]
}

#[inline]
pub fn output_pixel(prep: &PreparedEdit, mut rgb: [f64; 3]) -> [f64; 3] {
    let mut r = rgb[0];
    let mut g = rgb[1];
    let mut b = rgb[2];
    if prep.linear {
        let hi = if r >= g {
            if r >= b { 0 } else { 2 }
        } else if g >= b {
            1
        } else {
            2
        };
        let lo = if r < g {
            if r < b { 0 } else { 2 }
        } else if g < b {
            1
        } else {
            2
        };
        let spread = rgb[hi] - rgb[lo] > 0.0 && hi != lo;
        let t = if spread {
            (rgb[3 - hi - lo] - rgb[lo]) / (rgb[hi] - rgb[lo])
        } else {
            0.0
        };
        rgb[0] = sigmoid(r, prep.raw_sigmoid);
        rgb[1] = sigmoid(g, prep.raw_sigmoid);
        rgb[2] = sigmoid(b, prep.raw_sigmoid);
        if spread {
            rgb[3 - hi - lo] = rgb[lo] + t * (rgb[hi] - rgb[lo]);
        }
        return rgb;
    }
    if prep.shoulder_colour > 1.0 {
        let peak = r.max(g).max(b);
        let knee = SHOULDER_KNEE;
        if peak > knee {
            let chroma = ((peak - r.min(g).min(b).max(0.0)) / peak).min(1.0);
            let end = prep.shoulder + (prep.shoulder_colour - prep.shoulder) * chroma;
            if end > 1.0 {
                let u = (peak - knee) / (1.0 - knee);
                let top = (end - knee) / (1.0 - knee);
                let mapped = knee + (1.0 - knee) * (u * (1.0 + u / (top * top))) / (1.0 + u);
                let gain = mapped / peak;
                r *= gain;
                g *= gain;
                b *= gain;
            }
        }
    }
    [r, g, b]
}

pub const ENCODE_STEPS: usize = 16384;

pub struct Encoder {
    table: Box<[f64; ENCODE_STEPS + 1]>,
}

impl Encoder {
    pub fn new() -> Self {
        let mut v = Vec::with_capacity(ENCODE_STEPS + 1);
        for i in 0..=ENCODE_STEPS {
            v.push(linear_to_srgb(i as f64 / ENCODE_STEPS as f64) * 255.0);
        }
        let boxed: Box<[f64]> = v.into_boxed_slice();
        let table = match boxed.try_into() {
            Ok(arr) => arr,
            Err(_) => unreachable!(),
        };
        Self { table }
    }

    #[inline]
    pub fn level(&self, v: f64) -> f64 {
        if v <= 0.0 || v.is_nan() {
            return 0.0;
        }
        if v >= 1.0 {
            return 255.0;
        }
        let p = v * ENCODE_STEPS as f64;
        let i = p as usize;
        let t0 = self.table[i];
        let t1 = self.table[i + 1];
        t0 + (t1 - t0) * (p - i as f64)
    }

    #[inline]
    pub fn encode(&self, v: f64) -> u8 {
        js_round(self.level(v)) as u8
    }

    #[inline]
    pub fn unrounded(&self, v: f64) -> f64 {
        self.level(v) / 255.0
    }
}

impl Default for Encoder {
    fn default() -> Self {
        Self::new()
    }
}

#[inline]
pub fn build_srgb_decode_table() -> [f64; 256] {
    std::array::from_fn(|i| srgb_to_linear(i as f64 / 255.0))
}

#[inline]
pub fn apply_lut_f32(data: &[f32], n: usize, amount: f64, rgb: &mut [f64; 3]) {
    let last = n - 1;
    let last_f = last as f64;
    let at = |v: f64| -> (usize, f64) {
        let p = clamp01(v) * last_f;
        let i = if p >= last_f {
            last - 1
        } else {
            p.floor() as usize
        };
        (i, p - i as f64)
    };
    let (r0, fr) = at(rgb[0]);
    let (g0, fg) = at(rgb[1]);
    let (b0, fb) = at(rgb[2]);
    let row_stride = n * 3;
    let slice_stride = n * row_stride;

    let base000 = b0 * slice_stride + g0 * row_stride + r0 * 3;
    let base100 = base000 + 3;
    let base010 = base000 + row_stride;
    let base110 = base010 + 3;
    let base001 = base000 + slice_stride;
    let base101 = base001 + 3;
    let base011 = base001 + row_stride;
    let base111 = base011 + 3;

    for c in 0..3 {
        let v000 = data[base000 + c] as f64;
        let v100 = data[base100 + c] as f64;
        let v010 = data[base010 + c] as f64;
        let v110 = data[base110 + c] as f64;
        let v001 = data[base001 + c] as f64;
        let v101 = data[base101 + c] as f64;
        let v011 = data[base011 + c] as f64;
        let v111 = data[base111 + c] as f64;

        let x00 = v000 + (v100 - v000) * fr;
        let x10 = v010 + (v110 - v010) * fr;
        let x01 = v001 + (v101 - v001) * fr;
        let x11 = v011 + (v111 - v011) * fr;
        let y0 = x00 + (x10 - x00) * fg;
        let y1 = x01 + (x11 - x01) * fg;
        let looked = y0 + (y1 - y0) * fb;
        rgb[c] += (looked - rgb[c]) * amount;
    }
}

#[inline]
pub fn apply_lut_f64(data: &[f64], n: usize, amount: f64, rgb: &mut [f64; 3]) {
    let last = n - 1;
    let last_f = last as f64;
    let at = |v: f64| -> (usize, f64) {
        let p = clamp01(v) * last_f;
        let i = if p >= last_f {
            last - 1
        } else {
            p.floor() as usize
        };
        (i, p - i as f64)
    };
    let (r0, fr) = at(rgb[0]);
    let (g0, fg) = at(rgb[1]);
    let (b0, fb) = at(rgb[2]);
    let row_stride = n * 3;
    let slice_stride = n * row_stride;

    let base000 = b0 * slice_stride + g0 * row_stride + r0 * 3;
    let base100 = base000 + 3;
    let base010 = base000 + row_stride;
    let base110 = base010 + 3;
    let base001 = base000 + slice_stride;
    let base101 = base001 + 3;
    let base011 = base001 + row_stride;
    let base111 = base011 + 3;

    for c in 0..3 {
        let v000 = data[base000 + c];
        let v100 = data[base100 + c];
        let v010 = data[base010 + c];
        let v110 = data[base110 + c];
        let v001 = data[base001 + c];
        let v101 = data[base101 + c];
        let v011 = data[base011 + c];
        let v111 = data[base111 + c];

        let x00 = v000 + (v100 - v000) * fr;
        let x10 = v010 + (v110 - v010) * fr;
        let x01 = v001 + (v101 - v001) * fr;
        let x11 = v011 + (v111 - v011) * fr;
        let y0 = x00 + (x10 - x00) * fg;
        let y1 = x01 + (x11 - x01) * fg;
        let looked = y0 + (y1 - y0) * fb;
        rgb[c] += (looked - rgb[c]) * amount;
    }
}

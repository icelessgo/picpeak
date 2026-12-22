#![deny(unsafe_code)]

mod blur;
mod cube;
mod lut;
mod math;
mod render;
mod stats;

use napi::bindgen_prelude::{
    AsyncTask, Buffer, Either, Float32Array, Float64Array, Int16Array, Null, Result,
};
use napi::{Env, Error, Task};
use napi_derive::napi;

use math::EditParams;
use render::{render_edit_rgb as render_edit_rgb_core, validate_render_input, LutSpec, RenderConfig};

#[napi(object)]
#[derive(Default)]
pub struct EditRenderParams {
    pub exposure: Option<f64>,
    pub temperature: Option<f64>,
    pub tint: Option<f64>,
    pub contrast: Option<f64>,
    pub highlights: Option<f64>,
    pub shadows: Option<f64>,
    pub whites: Option<f64>,
    pub blacks: Option<f64>,
    pub saturation: Option<f64>,
    pub vibrance: Option<f64>,
    pub clarity: Option<f64>,
    pub sharpen: Option<f64>,
    pub bw: Option<bool>,
}

impl EditRenderParams {
    fn into_core(self) -> EditParams {
        EditParams {
            exposure: self.exposure.unwrap_or(0.0),
            temperature: self.temperature.unwrap_or(0.0),
            tint: self.tint.unwrap_or(0.0),
            contrast: self.contrast.unwrap_or(0.0),
            highlights: self.highlights.unwrap_or(0.0),
            shadows: self.shadows.unwrap_or(0.0),
            whites: self.whites.unwrap_or(0.0),
            blacks: self.blacks.unwrap_or(0.0),
            saturation: self.saturation.unwrap_or(0.0),
            vibrance: self.vibrance.unwrap_or(0.0),
            clarity: self.clarity.unwrap_or(0.0),
            sharpen: self.sharpen.unwrap_or(0.0),
            bw: self.bw.unwrap_or(false),
        }
    }
}

#[napi(object)]
#[derive(Default)]
pub struct EditRenderOptions {
    pub linear: Option<bool>,
    pub exposure_bias: Option<f64>,
    pub lut_size: Option<u32>,
    pub lut_data: Option<Float32Array>,
    pub lut_amount: Option<f64>,
}

#[napi(object)]
pub struct ToneStatsOutput {
    pub p005: f64,
    pub p10: f64,
    pub p50: f64,
    pub p99: f64,
    pub p995: f64,
    pub clipped: f64,
}

#[napi(object)]
pub struct ParseCubeOk {
    #[napi(ts_type = "true")]
    pub ok: bool,
    pub title: Either<String, Null>,
    pub size: u32,
    pub values: Float64Array,
}

#[napi(object)]
pub struct ParseCubeErr {
    #[napi(ts_type = "false")]
    pub ok: bool,
    pub error: String,
}

pub struct RenderEditTask {
    src: Option<Buffer>,
    config: std::result::Result<RenderConfig, String>,
}

#[napi]
impl Task for RenderEditTask {
    type Output = Vec<u8>;
    type JsValue = Buffer;

    fn compute(&mut self) -> Result<Self::Output> {
        let config = self.config.as_ref().map_err(|e| Error::from_reason(e.clone()))?;
        let src = self
            .src
            .as_deref()
            .ok_or_else(|| Error::from_reason("Missing source buffer".to_string()))?;
        render_edit_rgb_core(src, config).map_err(Error::from_reason)
    }

    fn resolve(&mut self, _env: Env, output: Self::Output) -> Result<Self::JsValue> {
        Ok(Buffer::from(output))
    }

    fn finally(mut self, _env: Env) -> Result<()> {
        // Explicit drop on the JS thread releases napi_ref synchronously.
        drop(self.src.take());
        Ok(())
    }
}

/// Applies a trilinear 3D LUT over interleaved 8-bit sRGB `rgb` (`len % 3 == 0`),
/// mixed by `amount` (`0..=1`), parallelized with `rayon`.
#[napi]
pub fn apply_lut_buffer(
    rgb: Buffer,
    lut_data: Float32Array,
    lut_size: u32,
    amount: f64,
) -> Result<Buffer> {
    let out = lut::apply_lut_buffer(rgb.as_ref(), lut_data.as_ref(), lut_size as usize, amount)
        .map_err(Error::from_reason)?;
    Ok(Buffer::from(out))
}

/// Exact 3-pass integer box blur matching `photoEditMath.blurPlane`.
#[napi]
pub fn blur_plane(
    plane: Int16Array,
    width: u32,
    height: u32,
    sigma: f64,
) -> Result<Int16Array> {
    let out = blur::blur_plane_owned(plane.as_ref(), width as usize, height as usize, sigma)
        .map_err(Error::from_reason)?;
    Ok(Int16Array::new(out))
}

/// Renders the plain (no geometry, no masks, no retouch) full-res 8-bit sRGB
/// or 16-bit LE linear two-pass edit pipeline off the Node.js event loop.
#[napi]
pub fn render_edit_rgb(
    src: Buffer,
    width: u32,
    height: u32,
    channels: u32,
    params: EditRenderParams,
    options: Option<EditRenderOptions>,
) -> AsyncTask<RenderEditTask> {
    let opts = options.unwrap_or_default();
    let linear = opts.linear.unwrap_or(false);
    let exposure_bias = opts.exposure_bias.unwrap_or(0.0);

    let lut_spec = match (opts.lut_data, opts.lut_size) {
        (Some(data), Some(size)) => Ok(Some(LutSpec {
            size: size as usize,
            data: data.as_ref().to_vec(),
            amount: opts.lut_amount.unwrap_or(1.0),
        })),
        (Some(_), None) => Err("lutSize is required when lutData is provided".to_string()),
        (None, _) => Ok(None),
    };

    let config = lut_spec.and_then(|lut| {
        let cfg = RenderConfig {
            width: width as usize,
            height: height as usize,
            channels: channels as usize,
            params: params.into_core(),
            linear,
            exposure_bias,
            lut,
        };
        validate_render_input(src.len(), &cfg)?;
        Ok(cfg)
    });

    AsyncTask::new(RenderEditTask {
        src: Some(src),
        config,
    })
}

/// Computes tone statistics (`p005`, `p10`, `p50`, `p99`, `p995`, `clipped`)
/// in O(N) time matching `photoEditMath.toneStats`.
#[napi]
pub fn tone_stats(luminances: Float32Array, white: Option<f64>) -> ToneStatsOutput {
    let r = stats::tone_stats(luminances.as_ref(), white.unwrap_or(1.0));
    ToneStatsOutput {
        p005: r.p005,
        p10: r.p10,
        p50: r.p50,
        p99: r.p99,
        p995: r.p995,
        clipped: r.clipped,
    }
}

/// Parses an Adobe/Resolve 3D `.cube` LUT file strictly, matching `photoEditFilters.parseCube`.
#[napi]
pub fn parse_cube(text: String) -> Either<ParseCubeOk, ParseCubeErr> {
    match cube::parse_cube(&text) {
        Ok(parsed) => Either::A(ParseCubeOk {
            ok: true,
            title: match parsed.title {
                Some(t) => Either::A(t),
                None => Either::B(Null),
            },
            size: parsed.size as u32,
            values: Float64Array::new(parsed.values),
        }),
        Err(error) => Either::B(ParseCubeErr { ok: false, error }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn js_round_matches_ecmascript() {
        assert_eq!(math::js_round(0.5), 1.0);
        assert_eq!(math::js_round(-0.5), 0.0);
        assert_eq!(math::js_round(-1.5), -1.0);
        assert_eq!(math::js_round(1.5), 2.0);
        assert_eq!(math::js_round(0.49999999999999994), 0.0);
    }

    #[test]
    fn boxes_for_gauss_basic() {
        assert_eq!(blur::boxes_for_gauss(0.0), [1, 1, 1]);
        assert_eq!(blur::boxes_for_gauss(1.0), [1, 1, 3]);
    }

    #[test]
    fn blur_plane_identity_on_constant() {
        let plane = vec![42_i16; 32 * 24];
        let out = blur::blur_plane_owned(&plane, 32, 24, 3.5).unwrap();
        assert_eq!(out, plane);
    }

    #[test]
    fn blur_plane_matches_direct_box_sum() {
        let width = 73usize;
        let height = 149usize;
        let plane: Vec<i16> = (0..(width * height))
            .map(|i| (((i * 1103515245 + 12345) >> 16) as i16).wrapping_rem(20000))
            .collect();
        let sigma = 2.7;
        let par_out = blur::blur_plane_owned(&plane, width, height, sigma).unwrap();

        // Single-threaded reference matching JS boxPass literally.
        let mut ref_plane = plane.clone();
        let mut ref_scratch = vec![0_i16; plane.len()];
        for size in blur::boxes_for_gauss(sigma) {
            let r = (size - 1) / 2;
            let span = (2 * r + 1) as f64;
            // H
            for y in 0..height {
                for x in 0..width {
                    let mut sum = 0_i64;
                    for j in -(r as isize)..=(r as isize) {
                        let sx = (x as isize + j).clamp(0, (width - 1) as isize) as usize;
                        sum += ref_plane[y * width + sx] as i64;
                    }
                    ref_scratch[y * width + x] = math::js_round(sum as f64 / span) as i16;
                }
            }
            // V
            for y in 0..height {
                for x in 0..width {
                    let mut sum = 0_i64;
                    for j in -(r as isize)..=(r as isize) {
                        let sy = (y as isize + j).clamp(0, (height - 1) as isize) as usize;
                        sum += ref_scratch[sy * width + x] as i64;
                    }
                    ref_plane[y * width + x] = math::js_round(sum as f64 / span) as i16;
                }
            }
        }
        assert_eq!(par_out, ref_plane);
    }

    #[test]
    fn tone_stats_matches_sorted() {
        let data: Vec<f32> = (0..1000)
            .map(|i| ((i * 73) % 1000) as f32 / 999.0)
            .collect();
        let s = stats::tone_stats(&data, 1.0);
        let mut sorted: Vec<f64> = data.iter().map(|&y| math::level_of(y as f64)).collect();
        sorted.sort_by(|a, b| a.total_cmp(b));
        let at = |q: f64| sorted[(q * (sorted.len() - 1) as f64).floor() as usize];
        assert_eq!(s.p005, at(0.005));
        assert_eq!(s.p10, at(0.1));
        assert_eq!(s.p50, at(0.5));
        assert_eq!(s.p99, at(0.99));
        assert_eq!(s.p995, at(0.995));
        assert!((s.clipped - 1.0 / 1000.0).abs() < 1e-12);
    }

    #[test]
    fn parse_cube_valid_identity() {
        let mut text = String::from("TITLE \"Identity #1\"\nLUT_3D_SIZE 2\n");
        for b in [0.0, 1.0] {
            for g in [0.0, 1.0] {
                for r in [0.0, 1.0] {
                    text.push_str(&format!("{r} {g} {b}\n"));
                }
            }
        }
        let parsed = cube::parse_cube(&text).unwrap();
        assert_eq!(parsed.title.as_deref(), Some("Identity #1"));
        assert_eq!(parsed.size, 2);
        assert_eq!(parsed.values.len(), 24);
    }

    #[test]
    fn parse_cube_rejects_1d() {
        let err = cube::parse_cube("LUT_1D_SIZE 16\n0 0 0\n").unwrap_err();
        assert!(err.contains("1D LUT"));
    }

    #[test]
    fn lut_identity_roundtrip() {
        let lut = vec![
            0.0_f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 1.0, 1.0, 0.0, 0.0, 0.0, 1.0, 1.0,
            0.0, 1.0, 0.0, 1.0, 1.0, 1.0, 1.0, 1.0,
        ];
        let rgb = vec![0_u8, 64, 128, 255, 10, 200];
        let out = lut::apply_lut_buffer(&rgb, &lut, 2, 1.0).unwrap();
        assert_eq!(out, rgb);
    }
}

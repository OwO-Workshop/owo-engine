//! SSIM (`>= 0.995`) visual regression runner and 3-up diff bundle generator
//! (`expected | actual | diff heatmap`).

#[cfg(not(target_arch = "wasm32"))]
use std::path::{Component, Path, PathBuf};

use crate::capture::{MAX_PNG_DIM, RgbaImage};
use crate::error::RenderError;
#[cfg(not(target_arch = "wasm32"))]
use crate::renderer::{CoreRenderer, SceneFrame};

/// Default visual regression pass threshold (`SSIM >= 0.995`, per OwO Engine spec).
pub const DEFAULT_SSIM_THRESHOLD: f64 = 0.995;

// Wang et al. (2004) stability constants for 8-bit [0, 255] dynamic range:
// C1 = (0.01 * 255)^2, C2 = (0.03 * 255)^2.
const SSIM_C1: f64 = 6.5025;
const SSIM_C2: f64 = 58.5225;
const SSIM_WINDOW: usize = 8;

/// Summary metrics for an SSIM comparison between an expected and actual RGBA8 image.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SsimReport {
    /// Structural Similarity Index (`[0.0, 1.0]`): mean RGB SSIM, bounded above by alpha SSIM when alpha differs.
    pub ssim: f64,
    /// True when `ssim >= threshold`.
    pub passed: bool,
    /// Threshold applied for this comparison.
    pub threshold: f64,
    /// Largest single-channel absolute byte difference across all pixels.
    pub max_channel_diff: u8,
    /// Number of pixels where at least one RGBA channel differed.
    pub differing_pixels: u64,
    /// Total pixel count (`width * height`).
    pub total_pixels: u64,
    pub width: u32,
    pub height: u32,
}

/// 3-up visual diff bundle (`expected | actual | diff heatmap`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffBundle {
    pub expected: RgbaImage,
    pub actual: RgbaImage,
    pub heatmap: RgbaImage,
    /// Horizontal 3-up composite (`width * 3` by `height`): `[expected | actual | heatmap]`.
    pub triptych: RgbaImage,
}

/// File paths written by [`DiffBundle::write_to_dir`].
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffBundlePaths {
    pub expected_png: PathBuf,
    pub actual_png: PathBuf,
    pub heatmap_png: PathBuf,
    pub triptych_png: PathBuf,
}

/// Result of a single visual regression check.
#[derive(Clone, Debug, PartialEq)]
pub struct VisualRegressionOutcome {
    pub scene_id: String,
    pub report: SsimReport,
    /// Populated automatically when `report.passed == false` (call [`DiffBundle::generate`] directly if needed on pass).
    pub diff_bundle: Option<DiffBundle>,
}

/// Visual regression runner enforcing `SSIM >= threshold` (default `0.995`) and emitting 3-up diff bundles on failure.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VisualRegressionRunner {
    threshold: f64,
}

impl Default for VisualRegressionRunner {
    fn default() -> Self {
        Self {
            threshold: DEFAULT_SSIM_THRESHOLD,
        }
    }
}

impl VisualRegressionRunner {
    /// Construct a runner with a custom SSIM threshold in `(0.0, 1.0]`.
    pub fn new(threshold: f64) -> Result<Self, RenderError> {
        validate_threshold(threshold)?;
        Ok(Self { threshold })
    }

    #[inline]
    #[must_use]
    pub const fn threshold(&self) -> f64 {
        self.threshold
    }

    /// Compare `expected` against `actual`, generating a 3-up [`DiffBundle`] if SSIM falls below threshold.
    pub fn compare(
        &self,
        scene_id: &str,
        expected: &RgbaImage,
        actual: &RgbaImage,
    ) -> Result<VisualRegressionOutcome, RenderError> {
        let report = compute_ssim(expected, actual, self.threshold)?;
        let diff_bundle = if report.passed {
            None
        } else {
            Some(DiffBundle::generate(expected, actual)?)
        };
        Ok(VisualRegressionOutcome {
            scene_id: scene_id.to_owned(),
            report,
            diff_bundle,
        })
    }

    /// Capture an offscreen viewport frame on native Metal/Lavapipe and compare it against `expected`.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn capture_and_compare(
        &self,
        renderer: &mut CoreRenderer,
        scene_id: &str,
        frame: &SceneFrame<'_>,
        expected: &RgbaImage,
    ) -> Result<VisualRegressionOutcome, RenderError> {
        let captured = renderer.viewport_capture(frame)?;
        self.compare(scene_id, expected, &captured.image)
    }
}

/// Compute exact `O(W * H)` sliding `8x8` window SSIM across RGB channels (plus alpha guard) using summed-area tables.
pub fn compute_ssim(
    expected: &RgbaImage,
    actual: &RgbaImage,
    threshold: f64,
) -> Result<SsimReport, RenderError> {
    validate_threshold(threshold)?;
    if expected.width() != actual.width() || expected.height() != actual.height() {
        return Err(RenderError::ImageDimensionMismatch {
            expected: [expected.width(), expected.height()],
            actual: [actual.width(), actual.height()],
        });
    }

    let width = expected.width() as usize;
    let height = expected.height() as usize;
    let exp_bytes = expected.as_bytes();
    let act_bytes = actual.as_bytes();

    let mut max_channel_diff = 0u8;
    let mut differing_pixels = 0u64;
    let mut alpha_differs = false;
    for (ep, ap) in exp_bytes
        .as_chunks::<4>()
        .0
        .iter()
        .zip(act_bytes.as_chunks::<4>().0.iter())
    {
        let mut px_max = 0u8;
        for c in 0..4 {
            px_max = px_max.max(ep[c].abs_diff(ap[c]));
        }
        if ep[3] != ap[3] {
            alpha_differs = true;
        }
        if px_max > 0 {
            differing_pixels += 1;
            max_channel_diff = max_channel_diff.max(px_max);
        }
    }

    let ssim = if differing_pixels == 0 {
        1.0
    } else {
        // Average RGB only so an opaque alpha=255 channel cannot dilute RGB regressions.
        let mut rgb_sum = 0.0f64;
        for ch in 0..3 {
            rgb_sum += channel_ssim_sat(exp_bytes, act_bytes, width, height, ch);
        }
        let rgb_ssim = rgb_sum / 3.0;
        let combined = if alpha_differs {
            rgb_ssim.min(channel_ssim_sat(exp_bytes, act_bytes, width, height, 3))
        } else {
            rgb_ssim
        };
        combined.clamp(0.0, 1.0)
    };

    Ok(SsimReport {
        ssim,
        passed: ssim >= threshold,
        threshold,
        max_channel_diff,
        differing_pixels,
        total_pixels: (width as u64) * (height as u64),
        width: expected.width(),
        height: expected.height(),
    })
}

impl DiffBundle {
    /// Generate a perceptual diff heatmap and 3-up composite (`[expected | actual | heatmap]`).
    pub fn generate(expected: &RgbaImage, actual: &RgbaImage) -> Result<Self, RenderError> {
        if expected.width() != actual.width() || expected.height() != actual.height() {
            return Err(RenderError::ImageDimensionMismatch {
                expected: [expected.width(), expected.height()],
                actual: [actual.width(), actual.height()],
            });
        }
        let w = expected.width();
        let h = expected.height();
        let triptych_w = w
            .checked_mul(3)
            .ok_or(RenderError::InvalidCaptureDimensions {
                width: w,
                height: h,
                max_dim: MAX_PNG_DIM,
            })?;
        if triptych_w > MAX_PNG_DIM {
            return Err(RenderError::InvalidCaptureDimensions {
                width: triptych_w,
                height: h,
                max_dim: MAX_PNG_DIM,
            });
        }

        let mut heatmap_bytes = Vec::with_capacity(expected.as_bytes().len());
        for (ep, ap) in expected
            .as_bytes()
            .as_chunks::<4>()
            .0
            .iter()
            .zip(actual.as_bytes().as_chunks::<4>().0.iter())
        {
            let diff = ep[0]
                .abs_diff(ap[0])
                .max(ep[1].abs_diff(ap[1]))
                .max(ep[2].abs_diff(ap[2]))
                .max(ep[3].abs_diff(ap[3]));
            heatmap_bytes.extend_from_slice(&diff_to_heatmap_rgba(diff));
        }
        let heatmap = RgbaImage::new(w, h, heatmap_bytes)?;

        let row_bytes = (w as usize) * 4;
        let mut triptych_bytes = Vec::with_capacity(row_bytes * 3 * (h as usize));
        for y in 0..h as usize {
            let start = y * row_bytes;
            let end = start + row_bytes;
            triptych_bytes.extend_from_slice(&expected.as_bytes()[start..end]);
            triptych_bytes.extend_from_slice(&actual.as_bytes()[start..end]);
            triptych_bytes.extend_from_slice(&heatmap.as_bytes()[start..end]);
        }
        let triptych = RgbaImage::new(triptych_w, h, triptych_bytes)?;

        Ok(Self {
            expected: expected.clone(),
            actual: actual.clone(),
            heatmap,
            triptych,
        })
    }

    /// Encode the 3-up `[expected | actual | heatmap]` composite as a lossless RGBA8 PNG.
    pub fn encode_triptych_png(&self) -> Result<Vec<u8>, RenderError> {
        self.triptych.encode_png()
    }

    /// Write `expected`, `actual`, `heatmap`, and 3-up `triptych` PNGs into `dir`.
    ///
    /// Fails closed on `..` path traversal, NUL bytes, unsafe `scene_id`, or symlinked targets.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn write_to_dir(&self, dir: &Path, scene_id: &str) -> Result<DiffBundlePaths, RenderError> {
        validate_scene_id(scene_id)?;
        validate_output_dir(dir)?;
        std::fs::create_dir_all(dir)
            .map_err(|e| RenderError::IoError(format!("create_dir_all: {e}")))?;
        reject_symlink(dir)?;

        let expected_png = dir.join(format!("{scene_id}-expected.png"));
        let actual_png = dir.join(format!("{scene_id}-actual.png"));
        let heatmap_png = dir.join(format!("{scene_id}-heatmap.png"));
        let triptych_png = dir.join(format!("{scene_id}-3up.png"));

        for path in [&expected_png, &actual_png, &heatmap_png, &triptych_png] {
            reject_symlink(path)?;
        }

        std::fs::write(&expected_png, self.expected.encode_png()?)
            .map_err(|e| RenderError::IoError(format!("write expected PNG: {e}")))?;
        std::fs::write(&actual_png, self.actual.encode_png()?)
            .map_err(|e| RenderError::IoError(format!("write actual PNG: {e}")))?;
        std::fs::write(&heatmap_png, self.heatmap.encode_png()?)
            .map_err(|e| RenderError::IoError(format!("write heatmap PNG: {e}")))?;
        std::fs::write(&triptych_png, self.triptych.encode_png()?)
            .map_err(|e| RenderError::IoError(format!("write 3-up triptych PNG: {e}")))?;

        Ok(DiffBundlePaths {
            expected_png,
            actual_png,
            heatmap_png,
            triptych_png,
        })
    }
}

fn validate_threshold(threshold: f64) -> Result<(), RenderError> {
    if !threshold.is_finite() || threshold <= 0.0 || threshold > 1.0 {
        return Err(RenderError::InvalidSsimThreshold(format!(
            "threshold must be finite and in (0.0, 1.0], got {threshold}"
        )));
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn validate_output_dir(dir: &Path) -> Result<(), RenderError> {
    let raw = dir.as_os_str();
    if raw.is_empty() {
        return Err(RenderError::IoError(
            "output directory path is empty".into(),
        ));
    }
    if raw.as_encoded_bytes().contains(&0) {
        return Err(RenderError::IoError(
            "output directory path contains NUL byte".into(),
        ));
    }
    for comp in dir.components() {
        if matches!(comp, Component::ParentDir) {
            return Err(RenderError::IoError(
                "output directory path must not contain '..' traversal".into(),
            ));
        }
    }
    let mut prefix = PathBuf::new();
    for comp in dir.components() {
        prefix.push(comp);
        reject_symlink(&prefix)?;
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn reject_symlink(path: &Path) -> Result<(), RenderError> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(RenderError::IoError(format!(
            "refusing to write through symlink: {}",
            path.display()
        ))),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(RenderError::IoError(format!("symlink_metadata: {e}"))),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn validate_scene_id(scene_id: &str) -> Result<(), RenderError> {
    if scene_id.is_empty()
        || scene_id.len() > 128
        || scene_id == "."
        || scene_id == ".."
        || scene_id.contains("..")
        || !scene_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(RenderError::InvalidSceneId(format!(
            "scene_id must be 1..=128 ASCII [A-Za-z0-9._-] without traversal: {scene_id:?}"
        )));
    }
    Ok(())
}

fn diff_to_heatmap_rgba(diff: u8) -> [u8; 4] {
    if diff == 0 {
        return [16, 16, 20, 255];
    }
    // Amplify small 1..=64 LSB differences so subtle visual regressions stand out clearly.
    let amp = (u16::from(diff) * 4).min(255) as u8;
    if amp < 128 {
        let t = amp * 2;
        [t, 128u8.saturating_add(t / 2), 255u8.saturating_sub(t), 255]
    } else {
        let t = (amp - 128) * 2;
        [255, 255u8.saturating_sub(t), t / 2, 255]
    }
}

fn channel_ssim_sat(
    exp_bytes: &[u8],
    act_bytes: &[u8],
    width: usize,
    height: usize,
    channel: usize,
) -> f64 {
    let stride = width + 1;
    let total = stride * (height + 1);
    let mut sx = vec![0.0f64; total];
    let mut sy = vec![0.0f64; total];
    let mut sxx = vec![0.0f64; total];
    let mut syy = vec![0.0f64; total];
    let mut sxy = vec![0.0f64; total];

    for y in 0..height {
        let mut row_x = 0.0f64;
        let mut row_y = 0.0f64;
        let mut row_xx = 0.0f64;
        let mut row_yy = 0.0f64;
        let mut row_xy = 0.0f64;
        let prev_row = y * stride;
        let cur_row = (y + 1) * stride;

        for x in 0..width {
            let idx = (y * width + x) * 4 + channel;
            let xv = f64::from(exp_bytes[idx]);
            let yv = f64::from(act_bytes[idx]);
            row_x += xv;
            row_y += yv;
            row_xx += xv * xv;
            row_yy += yv * yv;
            row_xy += xv * yv;

            let c = x + 1;
            sx[cur_row + c] = sx[prev_row + c] + row_x;
            sy[cur_row + c] = sy[prev_row + c] + row_y;
            sxx[cur_row + c] = sxx[prev_row + c] + row_xx;
            syy[cur_row + c] = syy[prev_row + c] + row_yy;
            sxy[cur_row + c] = sxy[prev_row + c] + row_xy;
        }
    }

    let win_w = width.min(SSIM_WINDOW);
    let win_h = height.min(SSIM_WINDOW);
    let n = (win_w * win_h) as f64;
    let inv_n = 1.0 / n;
    let windows_x = width - win_w + 1;
    let windows_y = height - win_h + 1;

    let mut ssim_sum = 0.0f64;
    for y in 0..windows_y {
        let y0 = y * stride;
        let y1 = (y + win_h) * stride;
        for x in 0..windows_x {
            let x0 = x;
            let x1 = x + win_w;
            let sum_x = sat_rect(&sx, y0, y1, x0, x1);
            let sum_y = sat_rect(&sy, y0, y1, x0, x1);
            let sum_xx = sat_rect(&sxx, y0, y1, x0, x1);
            let sum_yy = sat_rect(&syy, y0, y1, x0, x1);
            let sum_xy = sat_rect(&sxy, y0, y1, x0, x1);

            let mu_x = sum_x * inv_n;
            let mu_y = sum_y * inv_n;
            let var_x = (sum_xx * inv_n - mu_x * mu_x).max(0.0);
            let var_y = (sum_yy * inv_n - mu_y * mu_y).max(0.0);
            let cov_xy = sum_xy * inv_n - mu_x * mu_y;

            let num = (2.0 * mu_x * mu_y + SSIM_C1) * (2.0 * cov_xy + SSIM_C2);
            let den = (mu_x * mu_x + mu_y * mu_y + SSIM_C1) * (var_x + var_y + SSIM_C2);
            ssim_sum += num / den;
        }
    }

    ssim_sum / ((windows_x * windows_y) as f64)
}

#[inline]
fn sat_rect(sat: &[f64], y0: usize, y1: usize, x0: usize, x1: usize) -> f64 {
    sat[y1 + x1] - sat[y0 + x1] - sat[y1 + x0] + sat[y0 + x0]
}

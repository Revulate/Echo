//! Bounded CPU pixel transform cache for FFZ & BetterTTV emote modifiers.
//!
//! Transforms decoded BGRA `RenderImage` frames for static modifiers (`ffzX`,
//! `ffzY`, `l!`, `r!`, `ffzCursed`, etc.) and phase-quantized animated
//! modifiers (`ffzSpin`, `ffzRainbow`, `p!`, `ffzHyper`, `s!`, `ffzJam`,
//! `ffzBounce`, `ffzSlide`, `ffzArrive`, `ffzLeave`).
//!
//! Every cached `RenderImage` is owned through `OwnedModifiedImage`, whose
//! `Drop` queues `crate::cache::queue_render_image_drop` so GPUI's window
//! sprite atlas never leaks evicted modifier frames.

use std::borrow::Cow;
use std::collections::VecDeque;
use std::f32::consts::TAU;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Instant;

use echo_emote_core::emote_modifiers;
use gpui::RenderImage;
use image::{Frame, RgbaImage};
use rustc_hash::FxHashMap;

const MAX_MODIFIER_CACHE_ENTRIES: usize = 192;
const ANIMATION_PHASES: u8 = 16;

static ANIMATION_EPOCH: LazyLock<Instant> = LazyLock::new(Instant::now);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct ModifierCacheKey {
    source_id: gpui::ImageId,
    flags: u32,
    phase: u8,
}

struct OwnedModifiedImage(Arc<RenderImage>);

impl Drop for OwnedModifiedImage {
    fn drop(&mut self) {
        crate::cache::queue_render_image_drop(Arc::clone(&self.0));
    }
}

struct ModifierCache {
    entries: FxHashMap<ModifierCacheKey, Arc<OwnedModifiedImage>>,
    order: VecDeque<ModifierCacheKey>,
}

impl ModifierCache {
    fn new() -> Self {
        Self {
            entries: FxHashMap::default(),
            order: VecDeque::with_capacity(MAX_MODIFIER_CACHE_ENTRIES),
        }
    }

    fn get(&self, key: &ModifierCacheKey) -> Option<Arc<RenderImage>> {
        self.entries.get(key).map(|owned| Arc::clone(&owned.0))
    }

    fn insert(&mut self, key: ModifierCacheKey, image: Arc<RenderImage>) {
        if self.entries.contains_key(&key) {
            return;
        }
        while self.entries.len() >= MAX_MODIFIER_CACHE_ENTRIES {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            self.entries.remove(&oldest);
        }
        self.order.push_back(key);
        self.entries
            .insert(key, Arc::new(OwnedModifiedImage(image)));
    }
}

static MODIFIER_CACHE: LazyLock<Mutex<ModifierCache>> =
    LazyLock::new(|| Mutex::new(ModifierCache::new()));

/// Whether `modifier_flags` require transforming the source `RenderImage` pixels
/// (pure layout modifiers like `WIDE` / `BTTV_WIDE` / `ZERO_SPACE` need no pixel copy).
#[inline]
pub(super) fn needs_pixel_transform(flags: u32) -> bool {
    const PIXEL_FLAGS: u32 = emote_modifiers::FLIP_X
        | emote_modifiers::FLIP_Y
        | emote_modifiers::ROTATE_90
        | emote_modifiers::ROTATE_LEFT
        | emote_modifiers::ROTATE_RIGHT
        | emote_modifiers::CURSED
        | emote_modifiers::RAINBOW
        | emote_modifiers::PARTY
        | emote_modifiers::HYPER_RED
        | emote_modifiers::SHAKE
        | emote_modifiers::BTTV_SHAKE
        | emote_modifiers::SPIN
        | emote_modifiers::JAM
        | emote_modifiers::BOUNCE
        | emote_modifiers::SLIDE
        | emote_modifiers::APPEAR
        | emote_modifiers::LEAVE;
    (flags & PIXEL_FLAGS) != 0
}

#[inline]
pub(super) fn modifier_is_animated(flags: u32) -> bool {
    (flags & emote_modifiers::ANIMATED) != 0 && crate::backend::settings::get_animate_emotes()
}

/// Quantized animation phase in `0..ANIMATION_PHASES` for the current clock time.
fn current_phase(flags: u32) -> u8 {
    if !modifier_is_animated(flags) {
        return 0;
    }
    let elapsed_ms = ANIMATION_EPOCH.elapsed().as_millis() as u64;
    let cycle_ms = if (flags
        & (emote_modifiers::SHAKE | emote_modifiers::BTTV_SHAKE | emote_modifiers::HYPER_RED))
        != 0
    {
        640
    } else if (flags & (emote_modifiers::PARTY | emote_modifiers::JAM | emote_modifiers::BOUNCE))
        != 0
    {
        1200
    } else {
        1800
    };
    (((elapsed_ms % cycle_ms) * ANIMATION_PHASES as u64) / cycle_ms) as u8
}

/// Return a cached transformed `RenderImage` for `source` with `flags`.
pub(super) fn resolve_modified_image(
    source: &Arc<RenderImage>,
    flags: u32,
) -> Option<Arc<RenderImage>> {
    if !needs_pixel_transform(flags) {
        return Some(Arc::clone(source));
    }

    let phase = current_phase(flags);
    let key = ModifierCacheKey {
        source_id: source.id,
        flags,
        phase,
    };

    if let Ok(cache) = MODIFIER_CACHE.lock()
        && let Some(hit) = cache.get(&key)
    {
        return Some(hit);
    }

    let rendered = transform_render_image(source, flags, phase)?;
    if let Ok(mut cache) = MODIFIER_CACHE.lock() {
        cache.insert(key, Arc::clone(&rendered));
    }
    Some(rendered)
}

fn transform_render_image(source: &RenderImage, flags: u32, phase: u8) -> Option<Arc<RenderImage>> {
    let size = source.size(0);
    let src_w = usize::try_from(size.width.0).ok()?;
    let src_h = usize::try_from(size.height.0).ok()?;
    if src_w == 0 || src_h == 0 || src_w > 512 || src_h > 512 {
        return None;
    }

    let raw: Cow<'_, [u8]> = match source.as_bytes(0) {
        Some(bytes) => Cow::Borrowed(bytes),
        None => Cow::Owned(source.with_pixels(0, <[u8]>::to_vec)?),
    };
    if raw.len() < src_w * src_h * 4 {
        return None;
    }

    // Step 1: 90-degree rotation / flip geometry.
    let rot_cw = (flags & (emote_modifiers::ROTATE_90 | emote_modifiers::ROTATE_RIGHT)) != 0;
    let rot_ccw = (flags & emote_modifiers::ROTATE_LEFT) != 0 && !rot_cw;
    let flip_x = (flags & emote_modifiers::FLIP_X) != 0;
    let flip_y = (flags & emote_modifiers::FLIP_Y) != 0;

    let (dst_w, dst_h) = if rot_cw || rot_ccw {
        (src_h, src_w)
    } else {
        (src_w, src_h)
    };

    let mut stage = vec![0u8; dst_w * dst_h * 4];
    for y in 0..src_h {
        let sy = if flip_y { src_h - 1 - y } else { y };
        for x in 0..src_w {
            let sx = if flip_x { src_w - 1 - x } else { x };
            let (dx, dy) = if rot_cw {
                (src_h - 1 - y, x)
            } else if rot_ccw {
                (y, src_w - 1 - x)
            } else {
                (x, y)
            };
            let s_idx = (sy * src_w + sx) * 4;
            let d_idx = (dy * dst_w + dx) * 4;
            stage[d_idx..d_idx + 4].copy_from_slice(&raw[s_idx..s_idx + 4]);
        }
    }

    // Step 2: Animated spatial transforms (spin, slide, appear/leave, shake, bounce, jam).
    let animated = modifier_is_animated(flags);
    let t = phase as f32 / ANIMATION_PHASES as f32;
    let needs_spatial_anim = animated
        && (flags
            & (emote_modifiers::SPIN
                | emote_modifiers::SLIDE
                | emote_modifiers::APPEAR
                | emote_modifiers::LEAVE
                | emote_modifiers::SHAKE
                | emote_modifiers::BTTV_SHAKE
                | emote_modifiers::HYPER_RED
                | emote_modifiers::BOUNCE
                | emote_modifiers::JAM))
            != 0;

    let mut out = if needs_spatial_anim {
        apply_spatial_animation(&stage, dst_w, dst_h, flags, t)
    } else {
        stage
    };

    // Step 3: Color & alpha filters (cursed, rainbow, party, hyper_red, appear/leave fade).
    let hue_shift = if (flags & (emote_modifiers::RAINBOW | emote_modifiers::PARTY)) != 0 {
        if animated { t * 360.0 } else { 120.0 }
    } else {
        0.0
    };
    let is_cursed = (flags & emote_modifiers::CURSED) != 0;
    let is_hyper = (flags & emote_modifiers::HYPER_RED) != 0;
    let alpha_mul = if animated && (flags & emote_modifiers::APPEAR) != 0 {
        (t * 1.4).min(1.0)
    } else if animated && (flags & emote_modifiers::LEAVE) != 0 {
        (1.0 - t).max(0.05)
    } else {
        1.0
    };

    if hue_shift != 0.0 || is_cursed || is_hyper || (alpha_mul - 1.0).abs() > 0.001 {
        for px in out.chunks_exact_mut(4) {
            let a = px[3];
            if a == 0 {
                continue;
            }
            // GPUI RenderImage stores BGRA channels.
            let mut b = px[0] as f32;
            let mut g = px[1] as f32;
            let mut r = px[2] as f32;

            if is_cursed {
                let gray = 0.299 * r + 0.587 * g + 0.114 * b;
                let contrasted = ((gray - 128.0) * 2.4 + 128.0).clamp(0.0, 255.0);
                r = (contrasted * 0.92).clamp(0.0, 255.0);
                g = (contrasted * 0.85).clamp(0.0, 255.0);
                b = (contrasted * 0.78).clamp(0.0, 255.0);
            }
            if is_hyper {
                r = (r * 1.55 + 45.0).clamp(0.0, 255.0);
                g = (g * 0.45).clamp(0.0, 255.0);
                b = (b * 0.45).clamp(0.0, 255.0);
            }
            if hue_shift != 0.0 {
                (r, g, b) = rotate_hue(r, g, b, hue_shift);
            }

            px[0] = b.round().clamp(0.0, 255.0) as u8;
            px[1] = g.round().clamp(0.0, 255.0) as u8;
            px[2] = r.round().clamp(0.0, 255.0) as u8;
            if (alpha_mul - 1.0).abs() > 0.001 {
                px[3] = (a as f32 * alpha_mul).round().clamp(0.0, 255.0) as u8;
            }
        }
    }

    let buffer = RgbaImage::from_raw(dst_w as u32, dst_h as u32, out)?;
    Some(Arc::new(RenderImage::new(vec![Frame::new(buffer)])))
}

fn apply_spatial_animation(src: &[u8], w: usize, h: usize, flags: u32, t: f32) -> Vec<u8> {
    let mut dst = vec![0u8; w * h * 4];
    let wf = w as f32;
    let hf = h as f32;
    let cx = wf * 0.5;
    let cy = hf * 0.5;

    let mut angle = 0.0f32;
    if (flags & emote_modifiers::SPIN) != 0 {
        angle += t * TAU;
    }
    if (flags & emote_modifiers::JAM) != 0 {
        angle += (t * TAU).sin() * 0.18;
    }

    let mut tx = 0.0f32;
    let mut ty = 0.0f32;
    let mut sx = 1.0f32;
    let mut sy = 1.0f32;

    if (flags & emote_modifiers::BOUNCE) != 0 {
        let hop = (t * TAU).sin().abs();
        ty -= hop * hf * 0.16;
        sx *= 1.0 + (1.0 - hop) * 0.12;
        sy *= 1.0 - (1.0 - hop) * 0.10;
    }
    if (flags & emote_modifiers::JAM) != 0 {
        ty += (t * TAU * 2.0).sin() * hf * 0.07;
    }
    if (flags & (emote_modifiers::SHAKE | emote_modifiers::BTTV_SHAKE | emote_modifiers::HYPER_RED))
        != 0
    {
        let amp = if (flags & emote_modifiers::HYPER_RED) != 0 {
            wf.max(hf) * 0.08
        } else {
            wf.max(hf) * 0.05
        };
        tx += (t * TAU * 3.0).sin() * amp;
        ty += (t * TAU * 5.0).cos() * amp;
    }
    if (flags & emote_modifiers::APPEAR) != 0 {
        tx -= (1.0 - t) * wf * 0.6;
    }
    if (flags & emote_modifiers::LEAVE) != 0 {
        tx += t * wf * 0.6;
    }

    let slide_wrap = (flags & emote_modifiers::SLIDE) != 0;
    let slide_offset = if slide_wrap { t * wf } else { 0.0 };

    let cos_a = angle.cos();
    let sin_a = angle.sin();
    let inv_sx = if sx.abs() > 0.01 { 1.0 / sx } else { 1.0 };
    let inv_sy = if sy.abs() > 0.01 { 1.0 / sy } else { 1.0 };

    for y in 0..h {
        let py = y as f32 + 0.5 - cy - ty;
        for x in 0..w {
            let px = x as f32 + 0.5 - cx - tx;
            let rx = (px * cos_a + py * sin_a) * inv_sx + cx - slide_offset;
            let ry = (-px * sin_a + py * cos_a) * inv_sy + cy;

            let sx_i = if slide_wrap {
                (rx.floor() as isize).rem_euclid(w as isize) as usize
            } else {
                let floored = rx.floor() as isize;
                if floored < 0 || floored >= w as isize {
                    continue;
                }
                floored as usize
            };
            let sy_i = ry.floor() as isize;
            if sy_i < 0 || sy_i >= h as isize {
                continue;
            }
            let sy_i = sy_i as usize;

            let s_idx = (sy_i * w + sx_i) * 4;
            let d_idx = (y * w + x) * 4;
            dst[d_idx..d_idx + 4].copy_from_slice(&src[s_idx..s_idx + 4]);
        }
    }

    dst
}

fn rotate_hue(r: f32, g: f32, b: f32, degrees: f32) -> (f32, f32, f32) {
    let rad = degrees.to_radians();
    let cos_a = rad.cos();
    let sin_a = rad.sin();
    let k: f32 = 1.0 / 3.0;
    let sqrt_k = k.sqrt();

    let m00 = cos_a + (1.0 - cos_a) * k;
    let m01 = k * (1.0 - cos_a) - sqrt_k * sin_a;
    let m02 = k * (1.0 - cos_a) + sqrt_k * sin_a;
    let m10 = k * (1.0 - cos_a) + sqrt_k * sin_a;
    let m11 = cos_a + k * (1.0 - cos_a);
    let m12 = k * (1.0 - cos_a) - sqrt_k * sin_a;
    let m20 = k * (1.0 - cos_a) - sqrt_k * sin_a;
    let m21 = k * (1.0 - cos_a) + sqrt_k * sin_a;
    let m22 = cos_a + k * (1.0 - cos_a);

    (
        (r * m00 + g * m01 + b * m02).clamp(0.0, 255.0),
        (r * m10 + g * m11 + b * m12).clamp(0.0, 255.0),
        (r * m20 + g * m21 + b * m22).clamp(0.0, 255.0),
    )
}

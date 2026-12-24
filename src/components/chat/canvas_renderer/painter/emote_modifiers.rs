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

/// Pixel bytes the cache may hold. Animations cycle through their entries, so
/// a cache smaller than one cycle misses on every step whatever it evicts
/// first: the capacity is what keeps visible modifiers resident. A 56x56
/// emote takes 12.5 KB a pose and up to `ANIMATION_PHASES` poses a frame.
const MAX_MODIFIER_CACHE_BYTES: usize = 24 * 1024 * 1024;
/// Bounds the bookkeeping when the images are tiny.
const MAX_MODIFIER_CACHE_ENTRIES: usize = 4096;
const ANIMATION_PHASES: u8 = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct ModifierCacheKey {
    source_id: gpui::ImageId,
    flags: u32,
    /// `None` is the still image. It is not the first pose of the animation:
    /// that one is transparent for `APPEAR` and not tinted for `RAINBOW`.
    phase: Option<u8>,
}

struct OwnedModifiedImage(Arc<RenderImage>);

impl Drop for OwnedModifiedImage {
    fn drop(&mut self) {
        crate::cache::queue_render_image_drop(Arc::clone(&self.0));
    }
}

struct ModifierCache {
    entries: FxHashMap<ModifierCacheKey, OwnedModifiedImage>,
    /// Insertion order, oldest first.
    order: VecDeque<ModifierCacheKey>,
    /// Pixel bytes of `entries`.
    bytes: usize,
    max_bytes: usize,
}

impl ModifierCache {
    fn new(max_bytes: usize) -> Self {
        Self {
            entries: FxHashMap::default(),
            order: VecDeque::new(),
            bytes: 0,
            max_bytes,
        }
    }

    fn get(&self, key: &ModifierCacheKey) -> Option<Arc<RenderImage>> {
        self.entries.get(key).map(|owned| Arc::clone(&owned.0))
    }

    fn insert(&mut self, key: ModifierCacheKey, image: Arc<RenderImage>) {
        if self.entries.contains_key(&key) {
            return;
        }
        let image_bytes = image.byte_len(0);
        while self.bytes + image_bytes > self.max_bytes
            || self.entries.len() >= MAX_MODIFIER_CACHE_ENTRIES
        {
            // An image over the whole budget is still cached, alone, so that
            // its atlas tile is released like any other's.
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some(evicted) = self.entries.remove(&oldest) {
                self.bytes -= evicted.0.byte_len(0);
            }
        }
        self.bytes += image_bytes;
        self.order.push_back(key);
        self.entries.insert(key, OwnedModifiedImage(image));
    }
}

static MODIFIER_CACHE: LazyLock<Mutex<ModifierCache>> =
    LazyLock::new(|| Mutex::new(ModifierCache::new(MAX_MODIFIER_CACHE_BYTES)));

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
    (flags & emote_modifiers::ANIMATED) != 0 && crate::emote_renderer::animation_enabled()
}

/// Length of one pass through the phases of `flags`.
fn cycle_ms(flags: u32) -> u64 {
    if (flags & (emote_modifiers::SHAKE | emote_modifiers::BTTV_SHAKE | emote_modifiers::HYPER_RED))
        != 0
    {
        640
    } else if (flags & (emote_modifiers::PARTY | emote_modifiers::JAM | emote_modifiers::BOUNCE))
        != 0
    {
        1200
    } else {
        1800
    }
}

/// Animation phase in `0..ANIMATION_PHASES` at `time_ms`, and the milliseconds
/// until the next one. Only meaningful for flags that animate.
pub(super) fn phase_and_next_change(flags: u32, time_ms: u64) -> (u8, u64) {
    let cycle = cycle_ms(flags);
    let phases = u64::from(ANIMATION_PHASES);
    let position = time_ms % cycle;
    let phase = position * phases / cycle;
    let next_start = ((phase + 1) * cycle).div_ceil(phases);
    (phase as u8, next_start - position)
}

/// Phase of `flags` on the clock animated frames use; `None` while nothing
/// animates.
fn current_phase(flags: u32) -> Option<u8> {
    modifier_is_animated(flags).then(|| {
        phase_and_next_change(
            flags,
            crate::cache::frame_layer::current_animation_time_ms(),
        )
        .0
    })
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

    let started = Instant::now();
    let rendered = transform_render_image(source, flags, phase)?;
    crate::backend::metrics::record_emote_stage(
        "canvas.modifier_transform",
        started.elapsed(),
        rendered.byte_len(0) / 4,
    );
    if let Ok(mut cache) = MODIFIER_CACHE.lock() {
        cache.insert(key, Arc::clone(&rendered));
    }
    Some(rendered)
}

/// Draw `source` under `flags` in one pose: `phase` of the animation, or the
/// still image for `None`.
fn transform_render_image(
    source: &RenderImage,
    flags: u32,
    phase: Option<u8>,
) -> Option<Arc<RenderImage>> {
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
    let animated = phase.is_some();
    let t = f32::from(phase.unwrap_or(0)) / f32::from(ANIMATION_PHASES);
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

    let hue_rotation = (hue_shift != 0.0).then(|| HueRotation::new(hue_shift));

    if hue_rotation.is_some() || is_cursed || is_hyper || (alpha_mul - 1.0).abs() > 0.001 {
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
            if let Some(rotation) = &hue_rotation {
                (r, g, b) = rotation.apply(r, g, b);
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

/// Rotation of RGB colours around the grey axis, the same for a whole image.
struct HueRotation([f32; 9]);

impl HueRotation {
    fn new(degrees: f32) -> Self {
        let rad = degrees.to_radians();
        let cos_a = rad.cos();
        let sin_a = rad.sin();
        let k: f32 = 1.0 / 3.0;
        let sqrt_k = k.sqrt();

        let on_axis = cos_a + (1.0 - cos_a) * k;
        let next = k * (1.0 - cos_a) + sqrt_k * sin_a;
        let previous = k * (1.0 - cos_a) - sqrt_k * sin_a;
        Self([
            on_axis, previous, next, //
            next, on_axis, previous, //
            previous, next, on_axis,
        ])
    }

    #[inline]
    fn apply(&self, r: f32, g: f32, b: f32) -> (f32, f32, f32) {
        let m = &self.0;
        (
            (r * m[0] + g * m[1] + b * m[2]).clamp(0.0, 255.0),
            (r * m[3] + g * m[4] + b * m[5]).clamp(0.0, 255.0),
            (r * m[6] + g * m[7] + b * m[8]).clamp(0.0, 255.0),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    fn image(width: u32, height: u32) -> Arc<RenderImage> {
        Arc::new(RenderImage::new(vec![Frame::new(RgbaImage::new(
            width, height,
        ))]))
    }

    fn key(source: &RenderImage, phase: u8) -> ModifierCacheKey {
        ModifierCacheKey {
            source_id: source.id,
            flags: emote_modifiers::SPIN,
            phase: Some(phase),
        }
    }

    #[test]
    fn phases_change_exactly_when_announced() {
        for (flags, cycle) in [
            (emote_modifiers::SPIN, 1800),
            (emote_modifiers::PARTY, 1200),
            (emote_modifiers::SHAKE, 640),
        ] {
            let mut time_ms = 0;
            for expected in 0..ANIMATION_PHASES {
                let (phase, next) = phase_and_next_change(flags, time_ms);
                assert_eq!(phase, expected);
                assert!((1..=113).contains(&next));
                assert_eq!(phase_and_next_change(flags, time_ms + next - 1).0, phase);
                time_ms += next;
            }
            assert_eq!(time_ms, cycle);
            assert_eq!(phase_and_next_change(flags, time_ms).0, 0);
        }
    }

    #[test]
    fn the_modifier_cache_stays_within_its_byte_budget() {
        let source = image(1, 1);
        let mut cache = ModifierCache::new(3 * 10 * 10 * 4);
        for phase in 0..3 {
            cache.insert(key(&source, phase), image(10, 10));
        }
        assert_eq!(cache.bytes, 1200);

        // A second image under the same key changes nothing.
        cache.insert(key(&source, 2), image(10, 10));
        assert_eq!((cache.bytes, cache.entries.len()), (1200, 3));

        // One more evicts only the oldest, and a larger one as many as it needs.
        cache.insert(key(&source, 3), image(10, 10));
        assert!(cache.get(&key(&source, 0)).is_none());
        assert!(cache.get(&key(&source, 1)).is_some());
        assert_eq!((cache.bytes, cache.order.len()), (1200, 3));
        cache.insert(key(&source, 4), image(10, 15));
        assert!(cache.get(&key(&source, 2)).is_none());
        assert_eq!((cache.bytes, cache.entries.len()), (1000, 2));

        // One over the whole budget is held alone.
        cache.insert(key(&source, 5), image(20, 20));
        assert_eq!((cache.bytes, cache.entries.len()), (1600, 1));
        cache.insert(key(&source, 6), image(10, 10));
        assert_eq!((cache.bytes, cache.order.len()), (400, 1));
    }

    #[test]
    fn the_still_image_is_not_the_first_animated_pose() {
        const RED: [u8; 4] = [0, 0, 255, 255]; // BGRA
        let source = RenderImage::new(vec![Frame::new(RgbaImage::from_pixel(
            4,
            4,
            image::Rgba(RED),
        ))]);
        let mut cache = ModifierCache::new(MAX_MODIFIER_CACHE_BYTES);
        let mut first_pixel = |flags, phase| {
            let key = ModifierCacheKey {
                source_id: source.id,
                flags,
                phase,
            };
            assert!(cache.get(&key).is_none());
            cache.insert(key, transform_render_image(&source, flags, phase).unwrap());
            cache.get(&key).unwrap().as_bytes(0).unwrap()[..4].to_vec()
        };

        let arriving = first_pixel(emote_modifiers::APPEAR, Some(0));
        assert_eq!(arriving[3], 0);
        assert_eq!(first_pixel(emote_modifiers::APPEAR, None), RED);

        const GREEN: [u8; 4] = [0, 255, 0, 255];
        assert_eq!(first_pixel(emote_modifiers::RAINBOW, Some(0)), RED);
        assert_eq!(first_pixel(emote_modifiers::RAINBOW, None), GREEN);
    }

    #[test]
    fn hue_rotation_by_a_third_turns_red_to_green_to_blue() {
        let rotate = |degrees, (r, g, b)| {
            let (r, g, b) = HueRotation::new(degrees).apply(r, g, b);
            (r.round() as u8, g.round() as u8, b.round() as u8)
        };
        assert_eq!(rotate(120.0, (255.0, 0.0, 0.0)), (0, 255, 0));
        assert_eq!(rotate(240.0, (255.0, 0.0, 0.0)), (0, 0, 255));
        assert_eq!(rotate(120.0, (0.0, 200.0, 0.0)), (0, 0, 200));
        assert_eq!(rotate(90.0, (128.0, 128.0, 128.0)), (128, 128, 128));
        assert_eq!(rotate(360.0, (10.0, 20.0, 30.0)), (10, 20, 30));
    }
}

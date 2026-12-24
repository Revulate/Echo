//! Visible-range media preloading and visible animation/image readiness tracking.

use super::direct_paint::{animated_cache_state_tag, image_load_state_tag};
use super::media_preload::{
    VisibleMediaPlan, collect_message_visible_media, trigger_visible_animated_preload,
    trigger_visible_preload, trigger_visible_url_preload,
};
use super::*;
use crate::components::chat::canvas_renderer::async_layout::LayoutStatus;

/// Budget message scans for embed fetch discovery per render tick.
const EMBED_SCAN_MESSAGE_BUDGET: usize = 48;
/// Budget message scans for emote preload discovery per render tick.
const EMOTE_PRELOAD_MESSAGE_BUDGET: usize = 64;
/// Static-range emote preload rescan interval (keeps preload progress moving without 60fps scans).
const EMOTE_PRELOAD_INTERVAL: std::time::Duration = std::time::Duration::from_millis(120);

#[derive(Default)]
pub(super) struct VisibleImageMisses {
    pub(super) pending: bool,
    /// Earliest time the loader accepts a retry of a visible failed image.
    pub(super) next_failed_retry: Option<std::time::Instant>,
}

/// Visible animated images at their current decoded frames.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct VisibleAnimationFrame {
    /// Identifies the frames on screen, or `None` while one of them cannot be
    /// told apart yet: an animation is still loading or its current frame is
    /// not resident. Also `None` when nothing visible is animated.
    pub(super) signature: Option<u64>,
    /// Milliseconds until the earliest visible animation changes frame, or
    /// `None` when none of them has frame timing. Known even without a
    /// signature, so one image that is not ready does not slow the others.
    pub(super) next_change_ms: Option<u64>,
    /// Whether an emote modifier animates a visible image. It has no animation
    /// metadata to register, so this is what keeps the waker running for it.
    pub(super) modifiers_animate: bool,
}

/// Accumulates [`VisibleAnimationFrame`] over the visible animated images.
#[derive(Default)]
struct AnimationFrameScan {
    hasher: ahash::AHasher,
    count: usize,
    unproven: bool,
    next_change_ms: Option<u64>,
    modifiers_animate: bool,
}

impl AnimationFrameScan {
    /// Lower the time of the next visible change to `change_ms`.
    fn change_in(&mut self, change_ms: Option<u64>) {
        self.next_change_ms = match (self.next_change_ms, change_ms) {
            (Some(current), Some(candidate)) => Some(current.min(candidate)),
            (current, candidate) => current.or(candidate),
        };
    }

    /// Record the phase at `time_ms` of an animated emote modifier. An image
    /// that is itself animated is recorded besides this.
    fn modifier(&mut self, url: &str, flags: u32, time_ms: u64) {
        use std::hash::Hash;

        let (phase, change_ms) = super::emote_modifiers::phase_and_next_change(flags, time_ms);
        self.change_in(Some(change_ms));
        self.count += 1;
        url.hash(&mut self.hasher);
        flags.hash(&mut self.hasher);
        phase.hash(&mut self.hasher);
    }

    /// Record an animation's frame at the current time.
    fn frame(&mut self, url: &str, frame_index: u16, resident: bool, change_ms: Option<u64>) {
        use std::hash::Hash;

        // A frame that is due but not resident shows as soon as its refill
        // lands, so check again at the next point of the cadence.
        let change_ms = if resident { change_ms } else { Some(0) };
        self.change_in(change_ms);
        self.unproven |= !resident;
        self.count += 1;
        url.hash(&mut self.hasher);
        frame_index.hash(&mut self.hasher);
    }

    /// Record an animated image without frame timing. A failed one stays on its
    /// still image, so it only has to change the signature when it recovers.
    fn without_metadata(&mut self, url: &str, failed: bool) {
        use std::hash::Hash;

        self.unproven |= !failed;
        url.hash(&mut self.hasher);
        u16::MAX.hash(&mut self.hasher);
    }

    /// Record `url` as displayed at `time_ms`.
    fn image(
        &mut self,
        url: &str,
        metadata: Option<&crate::cache::frame_layer::AnimationMetadata>,
        time_ms: u64,
    ) {
        match metadata {
            Some(metadata) => {
                let frame_index = metadata.frame_index_at(time_ms);
                self.frame(
                    url,
                    frame_index,
                    image_cache::has_animated_frame(url, frame_index),
                    metadata.ms_until_next_frame(time_ms),
                );
            }
            None => self.without_metadata(
                url,
                matches!(
                    image_cache::get_animated_cache_state(url),
                    image_cache::AnimatedCacheState::Failed
                ),
            ),
        }
    }

    fn finish(mut self) -> VisibleAnimationFrame {
        use std::hash::{Hash, Hasher};

        let signature = (self.count > 0 && !self.unproven).then(|| {
            self.count.hash(&mut self.hasher);
            self.hasher.finish()
        });
        VisibleAnimationFrame {
            signature,
            next_change_ms: self.next_change_ms,
            modifiers_animate: self.modifiers_animate,
        }
    }
}

/// Whether a visible animated image needs no further load wake: its animation
/// is showing, or a static stand-in is showing and the animation will not
/// arrive (failed, never requested, or animation is turned off, when no
/// refill would follow). While the animation is still loading
/// behind a static stand-in the split must stay subscribed: the render that
/// registers the decoded animation is what starts its animation waker.
#[inline]
fn animated_image_settled(url: &str) -> bool {
    image_cache::get_current_animated_render_image(url).is_some()
        || (image_cache::get_cached_render_image(url).is_some()
            && (!crate::emote_renderer::animation_enabled()
                || !matches!(
                    image_cache::get_animated_cache_state(url),
                    image_cache::AnimatedCacheState::Loading
                )))
}

impl VisibleImageMisses {
    fn note(&mut self, failed: bool, url: &str) {
        if !failed {
            self.pending = true;
        } else if let Some(deadline) = image_cache::failed_media_retry_deadline(url) {
            // A retry that is due now is claimed by the image-load waker or this
            // frame's paint; keep the waker running to see it land.
            if deadline <= std::time::Instant::now() {
                self.pending = true;
            }
            self.next_failed_retry = Some(
                self.next_failed_retry
                    .map_or(deadline, |current| current.min(deadline)),
            );
        }
    }
}

impl CanvasMessageList {
    pub(super) fn schedule_hover_link_metadata(&mut self, cx: &mut Context<Self>) {
        let Some(url) = self.hovered_link_url().map(Arc::<str>::from) else {
            return;
        };
        if !crate::backend::bridge::hover_link_metadata_allowed(&url) {
            return;
        }
        let generation = self.wake_state.hover_generation;
        let Some(owner) = self.interaction_state.tooltip.owner_window else {
            return;
        };
        let mut updates = crate::backend::bridge::subscribe_embed_metadata_updates();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(150))
                .await;
            let occurrence = this
                .update(cx, |this, cx| {
                    if !this.hover_link_request_is_current(generation, &url)
                        || !owner
                            .update(cx, |_, window, _| window.is_window_hovered())
                            .unwrap_or(false)
                    {
                        return None;
                    }
                    let local = this.to_local_pos(this.interaction_state.tooltip.position);
                    let hitbox = this.interaction_state.hitbox_manager.hit_test(local)?;
                    let embed_id = match &hitbox.kind {
                        HitboxKind::Url { embed_id, .. }
                        | HitboxKind::EmbedPreview { embed_id, .. }
                        | HitboxKind::MediaInspector { embed_id, .. } => *embed_id,
                        _ => return None,
                    };
                    Some(crate::backend::embeds::state::PreviewOccurrence {
                        message_id: hitbox.message_id.to_string(),
                        embed_id,
                        resource_key: crate::backend::link_types::ResourceKey::for_url(&url),
                    })
                })
                .ok()
                .flatten();
            let Some(occurrence) = occurrence else {
                return;
            };
            let resource_key = occurrence.resource_key.clone();
            crate::backend::bridge::request_hover_link_metadata(Arc::clone(&url), occurrence);
            let timeout = cx
                .background_executor()
                .timer(std::time::Duration::from_secs(90));
            futures_util::pin_mut!(timeout);
            loop {
                let changed = tokio::select! {
                    update = updates.recv() => match update {
                        Ok(key) => key == resource_key,
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => true,
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    },
                    _ = timeout.as_mut() => break,
                };
                let keep_waiting = this
                    .update(cx, |this, cx| {
                        if !this.hover_link_request_is_current(generation, &url) {
                            return false;
                        }
                        if changed && crate::backend::bridge::get_embed_metadata(&url).is_some() {
                            this.sync_global_tooltip_overlay_from_state();
                            cx.notify();
                            return owner
                                .update(cx, |_, window, _| {
                                    if !window.is_window_hovered() {
                                        return false;
                                    }
                                    window.refresh();
                                    true
                                })
                                .unwrap_or(false);
                        }
                        true
                    })
                    .unwrap_or(false);
                if !keep_waiting {
                    break;
                }
            }
        })
        .detach();
    }

    fn hovered_link_url(&self) -> Option<&str> {
        match self.interaction_state.tooltip.hovered.as_ref()? {
            HitboxKind::Url { url, .. }
            | HitboxKind::EmbedPreview { url, .. }
            | HitboxKind::MediaInspector { url, .. } => Some(url.as_ref()),
            _ => None,
        }
    }

    fn hover_link_request_is_current(&self, generation: u64, url: &str) -> bool {
        self.wake_state.hover_generation == generation
            && self.is_tab_visible
            && !self.wake_state.window_hidden
            && self.scroll_controller.state.mouse_hovering_viewport
            && !self.interaction_state.selection.is_dragging
            && self.interaction_state.tooltip.should_show()
            && self.hovered_link_url() == Some(url)
            && crate::backend::bridge::hover_link_metadata_allowed(url)
    }

    pub(super) fn fetch_embeds_for_visible_range(&mut self, start_idx: usize, end_idx: usize) {
        use crate::backend::bridge::fetch_embed_metadata_async;

        if !matches!(
            crate::backend::settings::get_embed_display_mode(),
            crate::backend::settings::EmbedDisplayMode::Always
        ) || crate::backend::streamer_mode::should_hide_link_urls()
        {
            return;
        }

        let preload_start = start_idx.saturating_sub(8);
        let preload_end = (end_idx + 8).min(self.message_model.message_order.len());

        const EMBED_SCAN_INTERVAL: std::time::Duration = std::time::Duration::from_millis(300);
        let scan = self.preload_state.embed_scan.rows_to_scan(
            (preload_start, preload_end),
            0,
            EMBED_SCAN_INTERVAL,
            EMBED_SCAN_MESSAGE_BUDGET,
            std::time::Instant::now(),
        );
        if scan.is_empty() {
            return;
        }

        let mut media_plan = VisibleMediaPlan::with_capacity(0, scan.len(), 0);

        for idx in scan {
            let msg_id = &self.message_model.message_order[idx];
            let Some(message) = self.get_message(msg_id) else {
                continue;
            };
            if matches!(
                message.flags.system_type,
                Some(crate::backend::models::SystemMessageType::UploadSuccess { .. })
            ) {
                continue;
            }
            collect_message_visible_media(
                Some(&message.id),
                None,
                message.slots.as_ref(),
                false,
                true,
                None,
                &mut media_plan,
            );
        }

        for request in media_plan.embed_requests {
            let classified = crate::backend::link_types::classify_link(&request.url);
            if !crate::backend::settings::is_embed_classification_enabled(
                classified.provider,
                classified.content_kind,
            ) {
                continue;
            }
            let _ = fetch_embed_metadata_async(request.url, request.message_id, request.embed_id);
        }
    }

    /// Preload emote images for messages in visible range
    /// Triggers async emote loading for messages entering viewport during scroll
    /// Only triggers when viewport range actually changes to avoid spam
    pub(super) fn preload_emotes_for_visible_range(&mut self, start_idx: usize, end_idx: usize) {
        let _layout_context = self.enter_layout_context();
        let direction = self.detect_scroll_direction();
        let (margin_behind, margin_ahead) = self.get_adaptive_preload_margins(direction);

        let (preload_start, preload_end) = (
            start_idx.saturating_sub(margin_behind),
            (end_idx + margin_ahead).min(self.message_model.message_order.len()),
        );

        // A changed range starts at the viewport, not the margin behind it:
        // new messages land in the bottom rows, which a scan from
        // `preload_start` misses once the visible rows plus that margin exceed
        // the per-pass budget. Rows added since the last pass (an append, or a
        // rotation at the cap that kept the indices) are scanned at once.
        let scan = self.preload_state.emote_scan.rows_to_scan(
            (preload_start, preload_end),
            start_idx.saturating_sub(preload_start),
            EMOTE_PRELOAD_INTERVAL,
            EMOTE_PRELOAD_MESSAGE_BUDGET,
            std::time::Instant::now(),
        );
        if scan.is_empty() {
            return;
        }
        let range_len = preload_end.saturating_sub(preload_start);
        let scan_count = scan.len();

        let estimated_emotes = scan_count * 3;
        let mut media_plan = VisibleMediaPlan::with_capacity(estimated_emotes, 0, 0);
        let mut visible_users: Vec<(Arc<str>, Arc<str>, Arc<str>)> =
            Vec::with_capacity(range_len.min(scan_count));
        let mut visible_user_ids: rustc_hash::FxHashSet<&str> = rustc_hash::FxHashSet::default();
        let mut resolver: Option<(Arc<str>, crate::backend::slots::resolver::SlotResolver)> = None;
        let display_rules = crate::backend::settings::emote_display_rules_snapshot();

        for idx in scan {
            let msg_id = &self.message_model.message_order[idx];
            let Some(message) = self.get_message(msg_id) else {
                continue;
            };
            if resolver
                .as_ref()
                .is_none_or(|(channel, _)| channel.as_ref() != message.channel.as_ref())
            {
                resolver = Some((
                    Arc::clone(&message.channel),
                    crate::backend::slots::resolver::SlotResolver::new(Arc::clone(
                        &message.channel,
                    )),
                ));
            }
            let slot_resolver = &resolver.as_ref().expect("resolver initialized").1;

            if let Some(user_id) = message.user_id.as_ref()
                && visible_user_ids.insert(user_id.as_ref())
            {
                visible_users.push((
                    Arc::clone(user_id),
                    Arc::clone(&message.sender),
                    Arc::clone(&message.channel),
                ));
            }

            collect_message_visible_media(
                None,
                Some(slot_resolver),
                message.slots.as_ref(),
                true,
                false,
                display_rules
                    .as_deref()
                    .map(|rules| (rules, message.channel.as_ref())),
                &mut media_plan,
            );
        }

        trigger_visible_preload(
            &mut media_plan.emote_requests,
            "canvas.visible_preload.urls",
            image_cache::PreloadSource::VisibleChat,
        );
        trigger_visible_animated_preload(
            &mut media_plan.animated_emote_requests,
            "canvas.visible_preload.animated_urls",
            image_cache::PreloadSource::VisibleChat,
        );

        if !visible_users.is_empty() {
            if crate::backend::settings::get_show_live_chatter_indicator() {
                crate::backend::twitch_api::queue_visible_user_live_status_batch(&visible_users);
            }
            crate::backend::cosmetics::queue_visible_cosmetics_batch(visible_users);
        }
    }

    /// Prime async layouts for the current visible range (and any predicted landing zone)
    /// without forcing a synchronous render pass.
    pub fn prewarm_visible_layouts(&mut self) -> usize {
        let (start_idx, end_idx) = self.get_visible_range();
        self.preload_layouts_for_visible_range(start_idx, end_idx)
    }

    /// Preload the static image URLs that built layouts will draw through direct paint.
    ///
    /// This keeps image loading owned by the render/layout planning phase instead of
    /// letting `paint_single_image_direct` enqueue async work from the paint callback.
    pub(super) fn preload_static_images_for_visible_layouts(
        &mut self,
        start_idx: usize,
        end_idx: usize,
    ) -> usize {
        if self.viewport_state.visible_render_rows.is_empty() {
            return 0;
        }

        let current_range = (start_idx, end_idx);
        let range_changed =
            self.preload_state.last_layout_image_preload_range != Some(current_range);
        let elapsed = self.preload_state.last_layout_image_preload_time.elapsed();
        if !range_changed && elapsed < EMOTE_PRELOAD_INTERVAL {
            return 0;
        }

        self.preload_state.last_layout_image_preload_range = Some(current_range);
        self.preload_state.last_layout_image_preload_time = std::time::Instant::now();

        let estimated_urls = self
            .viewport_state
            .visible_render_rows
            .iter()
            .map(|row| row.layout.image_paint_commands.len())
            .sum();
        let mut media_plan = VisibleMediaPlan::with_capacity(0, 0, estimated_urls);

        for row in &self.viewport_state.visible_render_rows {
            for cmd in &row.layout.image_paint_commands {
                if !cmd.is_animated {
                    media_plan.static_image_urls.push(cmd.url.clone());
                }
            }
        }

        trigger_visible_url_preload(
            &mut media_plan.static_image_urls,
            "canvas.visible_layout_preload.urls",
            image_cache::PreloadSource::VisibleLayout,
        )
    }

    /// Re-request visible images that are missing and that nothing is loading.
    ///
    /// Static images are unserved when they are neither resident, downloading
    /// nor failed; animated ones while their decode is not loaded. A failed
    /// image whose retry is due is claimed here too, so the retry does not
    /// depend on a paint of that exact image. The loader's enqueue cooldowns
    /// and retry budget bound repeats.
    pub(super) fn request_unserved_visible_images(&self) -> usize {
        let mut static_urls: Vec<SharedString> = Vec::new();
        let mut requested = 0usize;
        let mut request = |url: &str, is_animated: bool, static_urls: &mut Vec<SharedString>| {
            if image_cache::has_cached_render_image(url) {
                return;
            }
            if is_animated {
                if image_cache::get_current_animated_render_image(url).is_some() {
                    return;
                }
                match image_cache::get_animated_cache_state(url) {
                    image_cache::AnimatedCacheState::NotLoaded => {
                        image_cache::trigger_animated_decode(
                            url,
                            image_cache::PreloadSource::VisibleChat,
                        );
                        requested += 1;
                    }
                    image_cache::AnimatedCacheState::Failed => {
                        if image_cache::retry_failed_media(
                            url,
                            true,
                            image_cache::PreloadSource::VisibleChat,
                        ) {
                            requested += 1;
                        }
                    }
                    // Deduplicated in flight; requeues a decode whose static
                    // fallback was evicted.
                    image_cache::AnimatedCacheState::Loading => {
                        image_cache::trigger_animated_decode(
                            url,
                            image_cache::PreloadSource::VisibleChat,
                        );
                    }
                    image_cache::AnimatedCacheState::Ready => {}
                }
                return;
            }
            match image_cache::get_state_and_downloading(url) {
                (image_cache::ImageLoadState::Failed, _) => {
                    if image_cache::retry_failed_media(
                        url,
                        false,
                        image_cache::PreloadSource::VisibleChat,
                    ) {
                        requested += 1;
                    }
                }
                (_, true) => {}
                _ => static_urls.push(SharedString::from(url.to_string())),
            }
        };

        for row in &self.viewport_state.visible_render_rows {
            for cmd in &row.layout.image_paint_commands {
                request(cmd.url.as_ref(), cmd.is_animated, &mut static_urls);
            }
            for segment in &row.layout.segments {
                if let LayoutSegment::UploadPreview {
                    thumbnail_url: Some(url),
                    ..
                }
                | LayoutSegment::EmbedPreview {
                    thumbnail_url: Some(url),
                    ..
                } = segment
                {
                    request(url.as_ref(), false, &mut static_urls);
                }
            }
            for line in &row.layout.shaped_lines {
                if let Some(paint) = line.seventv_paint.as_deref() {
                    for (url, animated) in paint.image_layers() {
                        request(url, animated, &mut static_urls);
                    }
                }
            }
        }

        let static_count = trigger_visible_url_preload(
            &mut static_urls,
            "canvas.image_waker.rerequest",
            image_cache::PreloadSource::VisibleLayout,
        );
        if static_count + requested > 0 {
            crate::backend::metrics::record_emote_event("canvas.image_waker.rerequest");
        }
        static_count + requested
    }

    /// Register visible decoded-animation metadata for images painted by the unified canvas,
    /// and (optionally) compute the current visible animation frame in the same pass.
    ///
    /// The animation scheduler runs before GPUI invokes canvas paint callbacks, so direct-paint
    /// animated emotes must publish visibility during render rather than from paint.
    ///
    /// Every metadata-resolved image is registered even when the signature is unavailable, so
    /// the waker keeps repainting until frames are ready.
    ///
    /// Returns `(registered_count, frame)`. `frame` matches
    /// [`Self::visible_animation_frame`]; without `want_frame` it holds only
    /// `modifiers_animate`.
    pub(super) fn register_visible_direct_paint_animations(
        &self,
        want_frame: bool,
    ) -> (usize, VisibleAnimationFrame) {
        let mut registered = 0usize;
        let frame = self.scan_visible_animations(want_frame, |metadata| {
            emote_renderer::register_visible_metadata(metadata);
            registered += 1;
        });
        (registered, frame)
    }

    /// Visible animated images at their current decoded frames, for the
    /// animation waker between renders.
    ///
    /// Must not register metadata: the waker does not own a render-frame
    /// `begin_split_frame` boundary. The render path gets the same value from
    /// [`Self::register_visible_direct_paint_animations`].
    pub(super) fn visible_animation_frame(&self) -> VisibleAnimationFrame {
        self.scan_visible_animations(true, |_| {})
    }

    /// Visit every visible animated image, animated emote modifier and name
    /// paint once, with one metadata probe per image. Without `want_frame` the
    /// returned frame holds only `modifiers_animate`.
    fn scan_visible_animations(
        &self,
        want_frame: bool,
        mut on_metadata: impl FnMut(Arc<crate::cache::frame_layer::AnimationMetadata>),
    ) -> VisibleAnimationFrame {
        use std::hash::Hash;

        let time_ms = crate::cache::frame_layer::animation_playback_time_ms();
        let mut scan = AnimationFrameScan::default();
        let mut visit = |scan: &mut AnimationFrameScan, url: &str| {
            let metadata = image_cache::get_animation_metadata(url);
            if want_frame {
                scan.image(url, metadata.as_deref(), time_ms);
            }
            let has_metadata = metadata.is_some();
            if let Some(metadata) = metadata {
                on_metadata(metadata);
            }
            has_metadata
        };

        for row in &self.viewport_state.visible_render_rows {
            let has_animated_name_paint = row.layout.shaped_lines.iter().any(|line| {
                line.seventv_paint
                    .as_deref()
                    .is_some_and(|paint| paint.is_animated())
            });
            if row.layout.animated_emote_count == 0 && !has_animated_name_paint {
                continue;
            }

            if want_frame {
                row.message_index.hash(&mut scan.hasher);
                row.layout.message_id_shared.as_ref().hash(&mut scan.hasher);
            }

            for (command_index, cmd) in row.layout.image_paint_commands.iter().enumerate() {
                let modifier_animates =
                    super::emote_modifiers::modifier_is_animated(cmd.modifier_flags);
                if !cmd.is_animated && !modifier_animates {
                    continue;
                }
                let url = cmd.url.as_ref();
                command_index.hash(&mut scan.hasher);
                // A modifier has nothing to move until its image is decoded.
                // The image-load waker renders the row again when that lands. An
                // image marked animated may turn out to be a still one: every
                // Twitch emote is marked, since its URL does not tell.
                let animation = cmd.is_animated && visit(&mut scan, url);
                if modifier_animates && (animation || image_cache::has_cached_render_image(url)) {
                    scan.modifiers_animate = true;
                    if want_frame {
                        scan.modifier(url, cmd.modifier_flags, time_ms);
                    }
                }
            }

            for (line_index, line) in row.layout.shaped_lines.iter().enumerate() {
                let Some(paint) = line.seventv_paint.as_deref() else {
                    continue;
                };
                for (url, animated) in paint.image_layers() {
                    if animated {
                        1u8.hash(&mut scan.hasher);
                        line_index.hash(&mut scan.hasher);
                        visit(&mut scan, url);
                    }
                }
            }
        }

        scan.finish()
    }

    /// Whether this split's current visible direct-paint rows are waiting on
    /// image cache fills, and whether a visible failed image is cooling down
    /// before its next retry.
    ///
    /// Keep this scoped to `visible_render_rows`: offscreen image loads must not wake this split,
    /// and image loads in another split must not force a layout/repaint here.
    pub(super) fn visible_image_load_misses(&self) -> VisibleImageMisses {
        let mut misses = VisibleImageMisses::default();
        for row in &self.viewport_state.visible_render_rows {
            for cmd in &row.layout.image_paint_commands {
                let url = cmd.url.as_ref();
                if cmd.is_animated {
                    if animated_image_settled(url) {
                        continue;
                    }
                    misses.note(
                        matches!(
                            image_cache::get_animated_cache_state(url),
                            image_cache::AnimatedCacheState::Failed
                        ),
                        url,
                    );
                } else if !image_cache::has_cached_render_image(url) {
                    misses.note(
                        matches!(
                            image_cache::get_state(url),
                            image_cache::ImageLoadState::Failed
                        ),
                        url,
                    );
                }
            }

            for segment in &row.layout.segments {
                let url = match segment {
                    LayoutSegment::UploadPreview {
                        thumbnail_url: Some(url),
                        ..
                    }
                    | LayoutSegment::EmbedPreview {
                        thumbnail_url: Some(url),
                        ..
                    } => url.as_ref(),
                    _ => continue,
                };
                if image_cache::has_cached_render_image(url) {
                    continue;
                }
                misses.note(
                    matches!(
                        image_cache::get_state(url),
                        image_cache::ImageLoadState::Failed
                    ),
                    url,
                );
            }

            for line in &row.layout.shaped_lines {
                let Some(paint) = line.seventv_paint.as_deref() else {
                    continue;
                };
                for (url, animated) in paint.image_layers() {
                    if animated {
                        if animated_image_settled(url) {
                            continue;
                        }
                        misses.note(
                            matches!(
                                image_cache::get_animated_cache_state(url),
                                image_cache::AnimatedCacheState::Failed
                            ),
                            url,
                        );
                    } else if !image_cache::has_cached_render_image(url) {
                        misses.note(
                            matches!(
                                image_cache::get_state(url),
                                image_cache::ImageLoadState::Failed
                            ),
                            url,
                        );
                    }
                }
            }
        }

        misses
    }

    /// Hash unresolved visible image state for this split only.
    ///
    /// A global image-ready generation is too coarse: when one split scrolls into
    /// uncached emotes, unrelated splits with any pending image can repaint. This
    /// signature changes only when one of this split's visible unresolved image
    /// URLs changes readiness/retry state.
    pub(super) fn visible_image_load_signature(&self) -> Option<u64> {
        if self.viewport_state.visible_render_rows.is_empty() {
            return None;
        }

        use std::hash::{Hash, Hasher};

        let mut hasher = ahash::AHasher::default();
        let mut pending_count = 0usize;

        for row in &self.viewport_state.visible_render_rows {
            row.message_index.hash(&mut hasher);
            row.layout.message_id_shared.as_ref().hash(&mut hasher);

            for (command_index, cmd) in row.layout.image_paint_commands.iter().enumerate() {
                if cmd.is_animated {
                    if animated_image_settled(cmd.url.as_ref()) {
                        continue;
                    }

                    let state = image_cache::get_animated_cache_state(cmd.url.as_ref());
                    let can_retry = image_cache::should_retry(cmd.url.as_ref());
                    if matches!(state, image_cache::AnimatedCacheState::Failed) && !can_retry {
                        continue;
                    }

                    row.message_index.hash(&mut hasher);
                    command_index.hash(&mut hasher);
                    cmd.url.as_ref().hash(&mut hasher);
                    1u8.hash(&mut hasher);
                    animated_cache_state_tag(&state).hash(&mut hasher);
                    can_retry.hash(&mut hasher);
                    pending_count += 1;
                } else {
                    if image_cache::has_cached_render_image(cmd.url.as_ref()) {
                        continue;
                    }

                    let (state, downloading) =
                        image_cache::get_state_and_downloading(cmd.url.as_ref());
                    let can_retry = image_cache::should_retry(cmd.url.as_ref());
                    if matches!(state, image_cache::ImageLoadState::Failed) && !can_retry {
                        continue;
                    }

                    row.message_index.hash(&mut hasher);
                    command_index.hash(&mut hasher);
                    cmd.url.as_ref().hash(&mut hasher);
                    0u8.hash(&mut hasher);
                    image_load_state_tag(&state).hash(&mut hasher);
                    downloading.hash(&mut hasher);
                    can_retry.hash(&mut hasher);
                    pending_count += 1;
                }
            }

            for (segment_index, segment) in row.layout.segments.iter().enumerate() {
                let url = match segment {
                    LayoutSegment::UploadPreview {
                        thumbnail_url: Some(url),
                        ..
                    }
                    | LayoutSegment::EmbedPreview {
                        thumbnail_url: Some(url),
                        ..
                    } => url,
                    _ => continue,
                };
                if image_cache::has_cached_render_image(url.as_ref()) {
                    continue;
                }

                let (state, downloading) = image_cache::get_state_and_downloading(url.as_ref());
                let can_retry = image_cache::should_retry(url.as_ref());
                if matches!(state, image_cache::ImageLoadState::Failed) && !can_retry {
                    continue;
                }

                row.message_index.hash(&mut hasher);
                segment_index.hash(&mut hasher);
                url.as_ref().hash(&mut hasher);
                4u8.hash(&mut hasher);
                image_load_state_tag(&state).hash(&mut hasher);
                downloading.hash(&mut hasher);
                can_retry.hash(&mut hasher);
                pending_count += 1;
            }

            for (line_index, line) in row.layout.shaped_lines.iter().enumerate() {
                let Some(paint) = line.seventv_paint.as_deref() else {
                    continue;
                };
                for (url, animated) in paint.image_layers() {
                    if animated {
                        if animated_image_settled(url) {
                            continue;
                        }
                        let state = image_cache::get_animated_cache_state(url);
                        let can_retry = image_cache::should_retry(url);
                        if matches!(state, image_cache::AnimatedCacheState::Failed) && !can_retry {
                            continue;
                        }

                        line_index.hash(&mut hasher);
                        url.hash(&mut hasher);
                        3u8.hash(&mut hasher);
                        animated_cache_state_tag(&state).hash(&mut hasher);
                        can_retry.hash(&mut hasher);
                        pending_count += 1;
                    } else {
                        if image_cache::has_cached_render_image(url) {
                            continue;
                        }
                        let (state, downloading) = image_cache::get_state_and_downloading(url);
                        let can_retry = image_cache::should_retry(url);
                        if matches!(state, image_cache::ImageLoadState::Failed) && !can_retry {
                            continue;
                        }

                        line_index.hash(&mut hasher);
                        url.hash(&mut hasher);
                        2u8.hash(&mut hasher);
                        image_load_state_tag(&state).hash(&mut hasher);
                        downloading.hash(&mut hasher);
                        can_retry.hash(&mut hasher);
                        pending_count += 1;
                    }
                }
            }
        }

        if pending_count == 0 {
            return None;
        }

        pending_count.hash(&mut hasher);
        Some(hasher.finish())
    }
}

impl CanvasMessageList {
    /// Count async-layout requests issued for an offscreen range, skipping rows that
    /// are already visible or already have any cached layout width.
    fn request_layout_prewarm_range(
        &self,
        start_idx: usize,
        end_idx: usize,
        range: std::ops::Range<usize>,
    ) -> usize {
        let mut requested = 0usize;
        for idx in range {
            if (start_idx..end_idx).contains(&idx) {
                continue;
            }
            let Some(msg) = self.message_model.messages.get(idx) else {
                continue;
            };
            let Some(shared_id) = self.message_model.message_order.get(idx) else {
                continue;
            };
            if self.find_any_layout_for_message(shared_id).is_some() {
                continue;
            }
            match self.request_async_layout(msg) {
                LayoutStatus::Pending | LayoutStatus::Computing => {
                    requested = requested.saturating_add(1);
                }
                LayoutStatus::Ready(_) | LayoutStatus::Failed => {}
            }
        }
        requested
    }

    fn dispatch_layout_prewarm_window(
        &self,
        start_idx: usize,
        end_idx: usize,
        direction: ScrollDirection,
        window_start: usize,
        window_end: usize,
    ) -> usize {
        if matches!(direction, ScrollDirection::Up) {
            self.request_layout_prewarm_range(start_idx, end_idx, window_start..start_idx)
                .saturating_add(self.request_layout_prewarm_range(
                    start_idx,
                    end_idx,
                    end_idx..window_end,
                ))
        } else {
            self.request_layout_prewarm_range(start_idx, end_idx, end_idx..window_end)
                .saturating_add(self.request_layout_prewarm_range(
                    start_idx,
                    end_idx,
                    window_start..start_idx,
                ))
        }
    }

    fn landing_layout_prewarm_range(&self, message_count: usize) -> Option<(usize, usize)> {
        if !self.scroll_controller.state.scroll_animating {
            return None;
        }

        let current_offset = self.scroll_controller.offset;
        let target_offset = self.scroll_controller.state.scroll_desired;
        if (target_offset - current_offset).abs() < self.viewport_height * 0.35 {
            return None;
        }

        let (landing_start, landing_end) = self.get_visible_range_for_offset(target_offset, true);
        if landing_start >= landing_end {
            return None;
        }

        let margin = 12usize;
        Some((
            landing_start.saturating_sub(margin),
            landing_end.saturating_add(margin).min(message_count),
        ))
    }

    /// Velocity-proportional async-layout lookahead.
    ///
    /// Dispatches background layout for messages just outside the visible range,
    /// scaled by scroll direction and velocity using the same adaptive-margin
    /// heuristic the emote preloader already uses (`get_adaptive_preload_margins`).
    /// Without this, layouts are only requested on a visibility *miss* at render
    /// time, so a message entering view renders at its estimated height for at
    /// least one waker tick. Dispatching ahead of the scroll hides that latency.
    ///
    /// During smooth-scroll animation we also prewarm the *landing* viewport
    /// around `scroll_desired`, so decelerating into a distant stop does not wait
    /// for the visible-range lookahead to catch up one frame at a time.
    pub(super) fn preload_layouts_for_visible_range(
        &mut self,
        start_idx: usize,
        end_idx: usize,
    ) -> usize {
        let message_count = self.message_model.messages.len();
        if message_count == 0 || start_idx >= end_idx {
            return 0;
        }

        let direction = self.detect_scroll_direction();
        let (behind, ahead) = self.get_adaptive_preload_margins(direction);

        let predictive = self.predictive_lookahead_boost();
        let (behind, ahead) = match direction {
            ScrollDirection::Down => (behind, ahead.saturating_add(predictive)),
            ScrollDirection::Up => (behind.saturating_add(predictive), ahead),
            ScrollDirection::Static => (behind, ahead),
        };

        let window_start = start_idx.saturating_sub(behind);
        let window_end = end_idx.saturating_add(ahead).min(message_count);

        let mut requested = 0usize;
        let window = (window_start, window_end);
        if self.preload_state.last_layout_lookahead_range != Some(window) {
            self.preload_state.last_layout_lookahead_range = Some(window);
            requested = requested.saturating_add(self.dispatch_layout_prewarm_window(
                start_idx,
                end_idx,
                direction,
                window_start,
                window_end,
            ));
        }

        if let Some(landing_window) = self.landing_layout_prewarm_range(message_count) {
            if self.preload_state.last_layout_landing_range != Some(landing_window) {
                self.preload_state.last_layout_landing_range = Some(landing_window);
                requested = requested.saturating_add(self.dispatch_layout_prewarm_window(
                    start_idx,
                    end_idx,
                    direction,
                    landing_window.0,
                    landing_window.1,
                ));
            }
        } else {
            self.preload_state.last_layout_landing_range = None;
        }

        requested
    }
}

/// Whether every row in `current` that was not in `previous` (row-index
/// ranges, end exclusive) is a row added since: at or after `new_rows_from`.
/// True as well when no row entered.
pub(super) fn only_new_rows_entered(
    (previous_start, previous_end): (usize, usize),
    (start, end): (usize, usize),
    new_rows_from: Option<usize>,
) -> bool {
    if start < previous_start.min(end) {
        return false;
    }
    let entered_from = previous_end.max(start);
    end <= entered_from || new_rows_from.is_some_and(|from| from <= entered_from)
}

#[cfg(test)]
mod tests {
    use super::super::state::RangeScan;
    use super::only_new_rows_entered;
    use core::prelude::v1::test;
    use std::time::{Duration, Instant};

    #[test]
    fn a_range_scan_covers_new_rows_at_once_and_the_rest_on_its_interval() {
        const INTERVAL: Duration = Duration::from_millis(120);
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut scan = RangeScan::initial();
        let first = scan.rows_to_scan((70, 100), 20, INTERVAL, 64, at(0));
        assert_eq!(first.len(), 30, "a new range is scanned whole");
        assert_eq!(first[0], 90, "from the restart offset");

        // A rotation at the cap: one row left the front, one arrived.
        scan.shift_after_front_drop(1);
        scan.note_new_rows(99);
        assert_eq!(scan.rows_to_scan((70, 100), 20, INTERVAL, 64, at(10)), [99]);
        assert!(
            scan.rows_to_scan((70, 100), 20, INTERVAL, 64, at(20))
                .is_empty()
        );

        // The round robin on its interval, budgeted.
        assert_eq!(
            scan.rows_to_scan((70, 100), 20, INTERVAL, 8, at(130)).len(),
            8
        );

        // Scrolled to older rows: the range changed for another reason.
        scan.note_new_rows(99);
        let scrolled = scan.rows_to_scan((60, 90), 5, INTERVAL, 64, at(140));
        assert_eq!(scrolled.len(), 30);
        assert_eq!(scrolled[0], 65);
        assert!(!scan.has_new_rows());

        // Every scanned row is listed once when new rows fall in the round robin.
        scan.note_new_rows(88);
        let both = scan.rows_to_scan((60, 90), 0, INTERVAL, 64, at(400));
        let mut unique = both.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), both.len());
        assert_eq!(both[..2], [88, 89]);
    }

    #[test]
    fn only_rows_added_since_the_last_pass_skip_the_full_rescan() {
        for (previous, current, new_rows_from, expected, why) in [
            ((70, 100), (70, 100), None, true, "unchanged"),
            ((69, 99), (70, 100), Some(99), true, "rotation at the cap"),
            ((69, 98), (69, 98), None, true, "held arrival at the cap"),
            (
                (70, 100),
                (73, 103),
                Some(100),
                true,
                "following three appended rows",
            ),
            (
                (70, 100),
                (73, 103),
                Some(101),
                false,
                "a row entered that is not new",
            ),
            (
                (70, 100),
                (73, 103),
                None,
                false,
                "rows entered and none are new",
            ),
            (
                (70, 100),
                (60, 90),
                Some(95),
                false,
                "scrolled up over old rows",
            ),
            ((70, 100), (75, 95), None, true, "range shrank"),
            (
                (70, 100),
                (120, 150),
                Some(110),
                true,
                "jumped down over new rows only",
            ),
            (
                (70, 100),
                (120, 150),
                Some(130),
                false,
                "jumped over rows not new",
            ),
        ] {
            assert_eq!(
                only_new_rows_entered(previous, current, new_rows_from),
                expected,
                "{why}"
            );
        }
    }

    #[test]
    fn a_failed_animation_does_not_hide_the_timing_of_the_others() {
        let mut scan = super::AnimationFrameScan::default();
        scan.without_metadata("failed", true);
        scan.frame("ready", 3, true, Some(30));
        let frame = scan.finish();
        assert!(frame.signature.is_some());
        assert_eq!(frame.next_change_ms, Some(30));

        let mut recovered = super::AnimationFrameScan::default();
        recovered.frame("failed", 0, true, Some(80));
        recovered.frame("ready", 3, true, Some(30));
        assert_ne!(recovered.finish().signature, frame.signature);
    }

    #[test]
    fn a_loading_animation_has_no_signature_but_keeps_the_timing_of_the_others() {
        let mut scan = super::AnimationFrameScan::default();
        scan.frame("ready", 3, true, Some(30));
        scan.without_metadata("loading", false);
        let frame = scan.finish();
        assert_eq!(frame.signature, None);
        assert_eq!(frame.next_change_ms, Some(30));
    }

    #[test]
    fn a_due_frame_that_is_not_resident_is_checked_at_the_next_tick() {
        let mut scan = super::AnimationFrameScan::default();
        scan.frame("ready", 3, true, Some(30));
        scan.frame("refilling", 1, false, Some(90));
        let frame = scan.finish();
        assert_eq!(frame.signature, None);
        assert_eq!(frame.next_change_ms, Some(0));
    }

    #[test]
    fn a_modifier_on_a_static_emote_is_an_animation_of_its_own() {
        use echo_emote_core::emote_modifiers::SPIN;

        let frame_at = |time_ms| {
            let mut scan = super::AnimationFrameScan::default();
            scan.modifier("static", SPIN, time_ms);
            scan.finish()
        };
        let first = frame_at(0);
        assert!(first.signature.is_some());
        // A spin takes 1800 ms in 16 steps.
        assert_eq!(first.next_change_ms, Some(113));
        assert_eq!(frame_at(112).signature, first.signature);
        assert_eq!(frame_at(112).next_change_ms, Some(1));
        assert_ne!(frame_at(113).signature, first.signature);
    }

    #[test]
    fn the_next_change_is_the_earlier_of_frame_and_modifier() {
        use echo_emote_core::emote_modifiers::SPIN;

        for (frame_change, expected) in [(30, 30), (500, 113)] {
            let mut scan = super::AnimationFrameScan::default();
            scan.frame("animated", 3, true, Some(frame_change));
            scan.modifier("animated", SPIN, 0);
            assert_eq!(scan.finish().next_change_ms, Some(expected));
        }
    }

    #[test]
    fn no_visible_animation_has_no_signature_or_timing() {
        assert_eq!(
            super::AnimationFrameScan::default().finish(),
            Default::default()
        );
    }
}

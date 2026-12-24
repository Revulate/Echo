//! Render-unit grouping for resolved message slots.
//!
//! This keeps zero-width emote layering explicit before layout. The parser still
//! stores individual slots, but consumers that render or preload media can work
//! with a logical base-emote-plus-overlays unit instead of rediscovering that
//! relationship locally.

use smallvec::SmallVec;
use std::sync::Arc;

use crate::backend::emotes::Emote;
use echo_emote_core::EmoteModifierPlacement;

use super::resolver::{ResolvedSlot, SlotResolver};
use super::{CheermoteData, MessageSlot};

const MAX_MODIFIERS_PER_EMOTE: usize = 16;

#[derive(Clone, Debug)]
pub struct EmoteRenderUnit {
    pub base: Arc<Emote>,
    pub overlays: SmallVec<[Arc<Emote>; 4]>,
    /// Active FFZ/BTTV modifier bitflags applied to this emote unit.
    pub modifier_flags: u32,
    /// Modifier emotes attached to this base emote (for tooltip display).
    pub modifiers: SmallVec<[Arc<Emote>; 2]>,
}

impl EmoteRenderUnit {
    fn new(base: Arc<Emote>) -> Self {
        Self {
            base,
            overlays: SmallVec::new(),
            modifier_flags: 0,
            modifiers: SmallVec::new(),
        }
    }

    fn add_overlay(&mut self, overlay: Arc<Emote>) {
        self.overlays.push(overlay);
    }

    fn add_modifier(&mut self, modifier: Arc<Emote>, active_mask: u32) -> bool {
        if self.modifiers.len() >= MAX_MODIFIERS_PER_EMOTE {
            return false;
        }
        self.modifier_flags |= modifier.modifier_flags & active_mask;
        self.modifiers.push(modifier);
        true
    }

    #[inline]
    pub fn for_each_emote(&self, mut visit: impl FnMut(&Arc<Emote>)) {
        visit(&self.base);
        for overlay in &self.overlays {
            visit(overlay);
        }
    }
}

#[derive(Clone, Debug)]
pub enum SlotRenderUnit {
    Text(Arc<str>),
    Emote(EmoteRenderUnit),
    /// Twitch-authoritative inline media. Kept separate from a link preview.
    TwitchGif {
        id: Arc<str>,
        url: Arc<str>,
        alt_text: Arc<str>,
    },
    /// A cheer word: an image and the amount in the tier's color. It takes no
    /// overlays or modifiers.
    Cheermote(Arc<CheermoteData>),
    Url {
        url: Arc<str>,
        embed_id: u32,
    },
    Mention(Arc<str>),
    Emoji {
        emoji: Arc<str>,
        url: Arc<str>,
    },
}

impl SlotRenderUnit {
    #[inline]
    pub fn is_substantive_content(&self) -> bool {
        matches!(
            self,
            SlotRenderUnit::Text(_)
                | SlotRenderUnit::Emote(_)
                | SlotRenderUnit::TwitchGif { .. }
                | SlotRenderUnit::Cheermote(_)
                | SlotRenderUnit::Url { .. }
                | SlotRenderUnit::Mention(_)
                | SlotRenderUnit::Emoji { .. }
        )
    }

    #[inline]
    pub fn for_each_emote(&self, visit: impl FnMut(&Arc<Emote>)) {
        if let SlotRenderUnit::Emote(unit) = self {
            unit.for_each_emote(visit);
        }
    }

    #[inline]
    pub fn for_each_url(&self, mut visit: impl FnMut(&Arc<str>, u32)) {
        if let SlotRenderUnit::Url { url, embed_id } = self {
            visit(url, *embed_id);
        }
    }
}

pub fn resolve_render_units(
    slots: &[MessageSlot],
    resolver: &SlotResolver,
    zero_width_enabled: bool,
) -> Vec<SlotRenderUnit> {
    let modifier_mask = crate::backend::settings::get_active_emote_modifier_mask();
    group_resolved_slots_with_modifiers(
        slots.iter().map(|slot| resolver.resolve(slot)),
        zero_width_enabled,
        modifier_mask,
    )
}

pub fn group_resolved_slots(
    resolved_slots: impl IntoIterator<Item = ResolvedSlot>,
    zero_width_enabled: bool,
) -> Vec<SlotRenderUnit> {
    group_resolved_slots_with_modifiers(resolved_slots, zero_width_enabled, 0)
}

pub fn group_resolved_slots_with_modifiers(
    resolved_slots: impl IntoIterator<Item = ResolvedSlot>,
    zero_width_enabled: bool,
    active_modifier_mask: u32,
) -> Vec<SlotRenderUnit> {
    let resolved_slots = resolved_slots.into_iter();
    let (lower_bound, upper_bound) = resolved_slots.size_hint();
    let mut units = Vec::with_capacity(upper_bound.unwrap_or(lower_bound));
    let mut pending_prefix_modifiers: SmallVec<[Arc<Emote>; 4]> = SmallVec::new();
    // Preserve whitespace-only separator between a prefix modifier and what follows,
    // or between a base emote and a potential suffix modifier.
    let mut deferred_space_after_prefix: Option<Arc<str>> = None;
    let mut deferred_space_after_emote: Option<Arc<str>> = None;

    let flush_pending_prefix = |pending: &mut SmallVec<[Arc<Emote>; 4]>,
                                deferred_space: &mut Option<Arc<str>>,
                                units: &mut Vec<SlotRenderUnit>| {
        if pending.is_empty() {
            if let Some(space) = deferred_space.take() {
                units.push(SlotRenderUnit::Text(space));
            }
            return;
        }
        for (idx, modifier) in pending.drain(..).enumerate() {
            if idx > 0 {
                units.push(SlotRenderUnit::Text(Arc::from(" ")));
            }
            units.push(SlotRenderUnit::Text(modifier.name.clone()));
        }
        if let Some(space) = deferred_space.take() {
            units.push(SlotRenderUnit::Text(space));
        }
    };

    for resolved in resolved_slots {
        match resolved {
            ResolvedSlot::Text(text) => {
                // Single-space separator can sit between prefix modifiers & emote,
                // or between an emote & a suffix modifier.
                let is_single_space = text.as_ref() == " ";
                if active_modifier_mask != 0 && is_single_space {
                    if !pending_prefix_modifiers.is_empty() {
                        deferred_space_after_prefix = Some(text);
                        continue;
                    }
                    if matches!(units.last(), Some(SlotRenderUnit::Emote(_)))
                        && deferred_space_after_emote.is_none()
                    {
                        deferred_space_after_emote = Some(text);
                        continue;
                    }
                }
                if let Some(space) = deferred_space_after_emote.take() {
                    units.push(SlotRenderUnit::Text(space));
                }
                flush_pending_prefix(
                    &mut pending_prefix_modifiers,
                    &mut deferred_space_after_prefix,
                    &mut units,
                );
                units.push(SlotRenderUnit::Text(text));
            }
            ResolvedSlot::Emote(emote) => {
                let placement = if active_modifier_mask != 0
                    && (emote.modifier_flags & active_modifier_mask) != 0
                {
                    emote.modifier_placement
                } else {
                    EmoteModifierPlacement::None
                };

                match placement {
                    EmoteModifierPlacement::Prefix => {
                        if let Some(space) = deferred_space_after_emote.take() {
                            units.push(SlotRenderUnit::Text(space));
                        }
                        if pending_prefix_modifiers.len() >= MAX_MODIFIERS_PER_EMOTE {
                            flush_pending_prefix(
                                &mut pending_prefix_modifiers,
                                &mut deferred_space_after_prefix,
                                &mut units,
                            );
                            units.push(SlotRenderUnit::Text(emote.name.clone()));
                        } else {
                            deferred_space_after_prefix = None;
                            pending_prefix_modifiers.push(emote);
                        }
                        continue;
                    }
                    EmoteModifierPlacement::Suffix => {
                        if !pending_prefix_modifiers.is_empty() {
                            flush_pending_prefix(
                                &mut pending_prefix_modifiers,
                                &mut deferred_space_after_prefix,
                                &mut units,
                            );
                            units.push(SlotRenderUnit::Text(emote.name.clone()));
                            continue;
                        }
                        if let Some(SlotRenderUnit::Emote(group)) = units.last_mut()
                            && group.add_modifier(emote.clone(), active_modifier_mask)
                        {
                            deferred_space_after_emote = None;
                            continue;
                        }
                        if let Some(space) = deferred_space_after_emote.take() {
                            units.push(SlotRenderUnit::Text(space));
                        }
                        units.push(SlotRenderUnit::Text(emote.name.clone()));
                        continue;
                    }
                    EmoteModifierPlacement::None => {
                        // Hidden FFZ/BTTV modifier emote when modifiers are disabled:
                        // render its name as text rather than an invisible placeholder.
                        if emote.modifier_placement != EmoteModifierPlacement::None
                            && (emote.modifier_flags & echo_emote_core::emote_modifiers::HIDDEN)
                                != 0
                        {
                            if let Some(space) = deferred_space_after_emote.take() {
                                units.push(SlotRenderUnit::Text(space));
                            }
                            flush_pending_prefix(
                                &mut pending_prefix_modifiers,
                                &mut deferred_space_after_prefix,
                                &mut units,
                            );
                            units.push(SlotRenderUnit::Text(emote.name.clone()));
                            continue;
                        }

                        if zero_width_enabled
                            && emote.zero_width
                            && pending_prefix_modifiers.is_empty()
                            && let Some(SlotRenderUnit::Emote(group)) = units.last_mut()
                        {
                            deferred_space_after_emote = None;
                            group.add_overlay(emote);
                            continue;
                        }

                        if let Some(space) = deferred_space_after_emote.take() {
                            units.push(SlotRenderUnit::Text(space));
                        }
                        deferred_space_after_prefix = None;
                        let mut unit = EmoteRenderUnit::new(emote);
                        for modifier in pending_prefix_modifiers.drain(..) {
                            unit.add_modifier(modifier, active_modifier_mask);
                        }
                        units.push(SlotRenderUnit::Emote(unit));
                    }
                }
            }
            ResolvedSlot::TwitchGif { id, url, alt_text } => {
                if let Some(space) = deferred_space_after_emote.take() {
                    units.push(SlotRenderUnit::Text(space));
                }
                flush_pending_prefix(
                    &mut pending_prefix_modifiers,
                    &mut deferred_space_after_prefix,
                    &mut units,
                );
                units.push(SlotRenderUnit::TwitchGif { id, url, alt_text });
            }
            ResolvedSlot::Cheermote(cheer) => {
                if let Some(space) = deferred_space_after_emote.take() {
                    units.push(SlotRenderUnit::Text(space));
                }
                flush_pending_prefix(
                    &mut pending_prefix_modifiers,
                    &mut deferred_space_after_prefix,
                    &mut units,
                );
                units.push(SlotRenderUnit::Cheermote(cheer));
            }
            ResolvedSlot::Url { url, embed_id } => {
                if let Some(space) = deferred_space_after_emote.take() {
                    units.push(SlotRenderUnit::Text(space));
                }
                flush_pending_prefix(
                    &mut pending_prefix_modifiers,
                    &mut deferred_space_after_prefix,
                    &mut units,
                );
                units.push(SlotRenderUnit::Url { url, embed_id });
            }
            ResolvedSlot::Mention(username) => {
                if let Some(space) = deferred_space_after_emote.take() {
                    units.push(SlotRenderUnit::Text(space));
                }
                flush_pending_prefix(
                    &mut pending_prefix_modifiers,
                    &mut deferred_space_after_prefix,
                    &mut units,
                );
                units.push(SlotRenderUnit::Mention(username));
            }
            ResolvedSlot::Emoji { emoji, url } => {
                if let Some(space) = deferred_space_after_emote.take() {
                    units.push(SlotRenderUnit::Text(space));
                }
                flush_pending_prefix(
                    &mut pending_prefix_modifiers,
                    &mut deferred_space_after_prefix,
                    &mut units,
                );
                units.push(SlotRenderUnit::Emoji {
                    emoji,
                    url: url.into(),
                });
            }
        }
    }

    if let Some(space) = deferred_space_after_emote.take() {
        units.push(SlotRenderUnit::Text(space));
    }
    flush_pending_prefix(
        &mut pending_prefix_modifiers,
        &mut deferred_space_after_prefix,
        &mut units,
    );

    units
}

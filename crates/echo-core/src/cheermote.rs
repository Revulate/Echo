//! Cheermotes: the images Twitch shows for words such as `Cheer100` in a
//! message sent with Bits.
//!
//! Twitch does not mark these words in the IRC `emotes` tag. A client gets the
//! prefixes a channel accepts from the API and matches them itself, and only in
//! a message whose `bits` tag says Bits were spent.

use std::sync::Arc;

use echo_emote_core::Emote;
use rustc_hash::FxHashMap;

use crate::slot::MessageSlot;

/// [`Emote::twitch_emote_type`] of a cheermote's image.
pub const CHEERMOTE_EMOTE_TYPE: &str = "cheermote";

/// The image and color of one prefix from `min_bits` up.
#[derive(Clone, Debug, PartialEq)]
pub struct CheermoteTier {
    pub min_bits: u32,
    /// Color of the amount, as Twitch's `#rrggbb`.
    pub color: Arc<str>,
    pub emote: Arc<Emote>,
}

/// One cheer word of a message: the tier's image, then the amount in the
/// tier's color.
#[derive(Clone, Debug, PartialEq)]
pub struct CheermoteData {
    /// The word as typed, for example `cheer150`.
    pub text: Arc<str>,
    prefix_len: usize,
    pub color: Arc<str>,
    pub emote: Arc<Emote>,
}

impl CheermoteData {
    /// The part of the word the image stands for.
    pub fn prefix(&self) -> &str {
        &self.text[..self.prefix_len]
    }

    /// The amount as typed.
    pub fn amount(&self) -> &str {
        &self.text[self.prefix_len..]
    }
}

/// The cheermotes one channel accepts, by lowercase prefix.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CheermoteSet {
    /// Tiers are sorted by `min_bits`, highest first.
    prefixes: FxHashMap<Box<str>, Arc<[CheermoteTier]>>,
}

impl CheermoteSet {
    pub fn insert(&mut self, prefix: &str, mut tiers: Vec<CheermoteTier>) {
        if prefix.is_empty() || tiers.is_empty() {
            return;
        }
        tiers.sort_by_key(|tier| std::cmp::Reverse(tier.min_bits));
        self.prefixes
            .insert(prefix.to_ascii_lowercase().into(), tiers.into());
    }

    /// Use `other`'s copy of every prefix both sets describe alike. Most
    /// prefixes work in all channels, so channels share them.
    pub fn share_prefixes(&mut self, other: &Self) {
        for (prefix, tiers) in &mut self.prefixes {
            if let Some(shared) = other.prefixes.get(prefix)
                && shared == tiers
            {
                *tiers = Arc::clone(shared);
            }
        }
    }

    /// Replace the cheer words in `slots`, the slots of a message sent with
    /// `bits`. Amounts are paid from `bits` in reading order; a word that asks
    /// for more than is left stays as it is.
    pub fn apply(&self, slots: Vec<MessageSlot>, bits: u32) -> Vec<MessageSlot> {
        if bits == 0 || self.prefixes.is_empty() {
            return slots;
        }
        let mut bits_left = bits;
        let mut output = Vec::with_capacity(slots.len() + 2);
        for slot in slots {
            match &slot {
                MessageSlot::Text(text) => {
                    let mut kept_from = 0;
                    for word in text.split_whitespace() {
                        let Some(cheer) = self.cheer(word, &mut bits_left) else {
                            continue;
                        };
                        let start = word.as_ptr() as usize - text.as_ptr() as usize;
                        // Like the parser does before an emote, drop the space.
                        push_text(&mut output, text[kept_from..start].trim_end());
                        output.push(cheer);
                        kept_from = start + word.len();
                    }
                    if kept_from == 0 {
                        output.push(slot);
                    } else {
                        push_text(&mut output, text[kept_from..].trim_end());
                    }
                }
                // An emote of the same name does not hide a paid cheer.
                MessageSlot::Emote(emote) => {
                    let cheer = self.cheer(&emote.name, &mut bits_left);
                    output.push(cheer.unwrap_or(slot));
                }
                _ => output.push(slot),
            }
        }
        output
    }

    /// The slot for `word` when it names a known prefix and an amount
    /// `bits_left` covers, taking the amount from it.
    fn cheer(&self, word: &str, bits_left: &mut u32) -> Option<MessageSlot> {
        let (prefix_len, amount, tier) = self.find(word)?;
        *bits_left = bits_left.checked_sub(amount)?;
        Some(MessageSlot::Cheermote(Arc::new(CheermoteData {
            text: Arc::from(word),
            prefix_len,
            color: Arc::clone(&tier.color),
            emote: Arc::clone(&tier.emote),
        })))
    }

    fn find(&self, word: &str) -> Option<(usize, u32, &CheermoteTier)> {
        let digits = word.bytes().rev().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return None;
        }
        let lowercase = word.to_ascii_lowercase();
        // A prefix may itself end in digits, so the amount is any run of the
        // last digits that does not start with a zero.
        (word.len() - digits..word.len())
            .filter(|&start| word.as_bytes()[start] != b'0')
            .find_map(|start| {
                let tiers = self.prefixes.get(&lowercase[..start])?;
                let amount = word[start..].parse().ok()?;
                let tier = tiers.iter().find(|tier| tier.min_bits <= amount)?;
                Some((start, amount, tier))
            })
    }
}

fn push_text(output: &mut Vec<MessageSlot>, text: &str) {
    if !text.is_empty() {
        output.push(MessageSlot::text(text));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::slot::{compute_structure_hash, slots_semantically_equal};
    use crate::slot_parser::{NoEmotes, TwitchEmoteMap, parse_to_slots};
    use echo_emote_core::EmoteProvider;

    fn emote(name: &str) -> Arc<Emote> {
        Arc::new(Emote {
            id: Arc::from(""),
            name: Arc::from(name),
            url: Arc::from(format!("https://example.com/{name}.gif")),
            provider: EmoteProvider::Twitch,
            channel: None,
            original_name: None,
            creator_name: None,
            twitch_owner_login: None,
            twitch_owner_id: None,
            twitch_emote_type: None,
            url_1x: None,
            url_2x: None,
            url_4x: None,
            zero_width: false,
            is_animated: true,
            width: Some(28),
            height: Some(28),
            modifier_flags: 0,
            modifier_placement: Default::default(),
            modifier_source: Default::default(),
        })
    }

    fn set() -> CheermoteSet {
        let tiers = |prefix: &str| {
            [(1, "#979797"), (1000, "#1db2a5"), (100, "#9c3ee8")]
                .map(|(min_bits, color)| CheermoteTier {
                    min_bits,
                    color: Arc::from(color),
                    emote: emote(&format!("{prefix}{min_bits}")),
                })
                .to_vec()
        };
        let mut set = CheermoteSet::default();
        for prefix in ["Cheer", "ninja22"] {
            set.insert(prefix, tiers(prefix));
        }
        set
    }

    fn slots(text: &str, bits: u32) -> Vec<MessageSlot> {
        set().apply(
            parse_to_slots(text, &TwitchEmoteMap::default(), &NoEmotes),
            bits,
        )
    }

    /// Each cheer as `[tier image|amount|color]`, everything else as typed.
    fn shown(text: &str, bits: u32) -> String {
        slots(text, bits)
            .iter()
            .map(|slot| match slot {
                MessageSlot::Cheermote(cheer) => {
                    format!("[{}|{}|{}]", cheer.emote.name, cheer.amount(), cheer.color)
                }
                slot => slot.as_text().to_string(),
            })
            .collect()
    }

    #[test]
    fn only_a_message_with_bits_has_cheermotes() {
        assert_eq!(shown("Cheer100 nice", 0), "Cheer100 nice");
        assert_eq!(shown("Cheer100 nice", 100), "[Cheer100|100|#9c3ee8] nice");
    }

    #[test]
    fn the_amount_picks_the_tier() {
        for (amount, tier) in [(1, 1), (99, 1), (100, 100), (999, 100), (1000, 1000)] {
            assert!(
                shown(&format!("cheer{amount}"), 5000)
                    .starts_with(&format!("[Cheer{tier}|{amount}|")),
                "{amount}"
            );
        }
    }

    #[test]
    fn a_cheer_is_a_whole_word_with_a_plain_amount() {
        for text in [
            "Cheer",
            "Cheer0",
            "Cheer010",
            "100",
            "xCheer100",
            "Cheer100!",
            "Cheers100",
            "Cheer99999999999",
            "Чир100",
        ] {
            assert_eq!(shown(text, u32::MAX), text);
        }
        assert_eq!(shown("NINJA22150", 200), "[ninja22100|150|#9c3ee8]");
    }

    #[test]
    fn cheers_are_paid_in_reading_order() {
        assert_eq!(
            shown("gg Cheer100 and Cheer1 Cheer100 Cheer4", 105),
            "gg[Cheer100|100|#9c3ee8] and[Cheer1|1|#979797] Cheer100[Cheer1|4|#979797]"
        );
    }

    #[test]
    fn the_slot_keeps_the_typed_word() {
        let slots = slots("cHeEr150", 150);
        assert_eq!(slots[0].as_text(), "cHeEr150");
        let MessageSlot::Cheermote(cheer) = &slots[0] else {
            panic!("expected a cheermote");
        };
        assert_eq!((cheer.prefix(), cheer.amount()), ("cHeEr", "150"));
        assert_eq!(slots[0].emote_source_text(), None);
    }

    #[test]
    fn a_cheer_wins_over_an_emote_of_the_same_name() {
        let slots = vec![
            MessageSlot::emote(emote("Cheer1")),
            MessageSlot::emote(emote("KEKW")),
        ];
        let slots = set().apply(slots, 1);
        assert!(matches!(slots[0], MessageSlot::Cheermote(_)));
        assert!(matches!(slots[1], MessageSlot::Emote(_)));
    }

    #[test]
    fn a_cheermote_changes_the_row_identity() {
        let (text, cheer) = (slots("Cheer100", 0), slots("Cheer100", 100));
        assert!(!slots_semantically_equal(&text, &cheer));
        assert_ne!(
            compute_structure_hash(&text),
            compute_structure_hash(&cheer)
        );
        assert!(slots_semantically_equal(&cheer, &slots("Cheer100", 100)));
        assert_eq!(
            compute_structure_hash(&cheer),
            compute_structure_hash(&slots("Cheer100", 100))
        );
    }

    #[test]
    fn equal_prefixes_are_shared_between_channels() {
        let first = set();
        let mut second = set();
        second.insert(
            "Cheer",
            vec![CheermoteTier {
                min_bits: 1,
                color: Arc::from("#ffffff"),
                emote: emote("other"),
            }],
        );
        second.share_prefixes(&first);
        let shared = |prefix: &str| Arc::ptr_eq(&first.prefixes[prefix], &second.prefixes[prefix]);
        assert!(shared("ninja22"));
        assert!(!shared("cheer"));
    }
}

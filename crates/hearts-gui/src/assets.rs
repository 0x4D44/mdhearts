//! Embedded images: the 52-card atlas, card backs and the app icon.

use eframe::egui::{
    self, ColorImage, Context, TextureFilter, TextureHandle, TextureId, TextureOptions,
};
use hearts_core::{Card, Suit};
use hearts_game::CardBack;
use std::collections::HashMap;

const ATLAS: &[u8] = include_bytes!("../../../assets/cards.png");
/// Size of one card in the atlas (see `assets/cards.json`).
pub const CARD_W: u32 = 224;
pub const CARD_H: u32 = 312;
/// Width / height of a card.
pub const CARD_ASPECT: f32 = CARD_W as f32 / CARD_H as f32;

/// Atlas row for each suit (`assets/cards.json`: spades, hearts, diamonds, clubs).
fn atlas_row(suit: Suit) -> u32 {
    match suit {
        Suit::Spades => 0,
        Suit::Hearts => 1,
        Suit::Diamonds => 2,
        Suit::Clubs => 3,
    }
}

/// Atlas column: ace first, then two .. king.
fn atlas_col(card: Card) -> u32 {
    ((card.rank.index() + 1) % 13) as u32
}

pub fn back_bytes(back: CardBack) -> &'static [u8] {
    match back {
        CardBack::Classic => include_bytes!("../../../assets/backs/classic.png"),
        CardBack::Blue => include_bytes!("../../../assets/backs/blue.png"),
        CardBack::Red => include_bytes!("../../../assets/backs/red.png"),
        CardBack::Grey => include_bytes!("../../../assets/backs/grey.png"),
        CardBack::Circuit => include_bytes!("../../../assets/backs/circuit.png"),
        CardBack::Neon => include_bytes!("../../../assets/backs/neon.png"),
        CardBack::Sailboat => include_bytes!("../../../assets/backs/sailboat.png"),
        CardBack::Sunset => include_bytes!("../../../assets/backs/sunset.png"),
        CardBack::Castle => include_bytes!("../../../assets/backs/castle.png"),
        CardBack::Fish => include_bytes!("../../../assets/backs/fish.png"),
    }
}

/// Smooth filtering with mipmaps so downscaled cards stay crisp.
const OPTIONS: TextureOptions = TextureOptions {
    magnification: TextureFilter::Linear,
    minification: TextureFilter::Linear,
    wrap_mode: egui::TextureWrapMode::ClampToEdge,
    mipmap_mode: Some(TextureFilter::Linear),
};

fn decode(bytes: &[u8]) -> Option<image::RgbaImage> {
    image::load_from_memory_with_format(bytes, image::ImageFormat::Png)
        .ok()
        .map(|i| i.to_rgba8())
}

fn to_color_image(img: &image::RgbaImage) -> ColorImage {
    ColorImage::from_rgba_unmultiplied([img.width() as usize, img.height() as usize], img.as_raw())
}

/// GPU textures for cards and backs.
pub struct Textures {
    cards: Vec<TextureHandle>,
    backs: HashMap<CardBack, TextureHandle>,
}

impl std::fmt::Debug for Textures {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Textures")
            .field("cards", &self.cards.len())
            .finish()
    }
}

impl Textures {
    /// Decodes the atlas and uploads one texture per card (separate textures avoid
    /// mipmap bleeding between neighbouring cards).
    pub fn load(ctx: &Context) -> Textures {
        let atlas = decode(ATLAS).expect("embedded card atlas is a valid PNG");
        let cards = Card::all()
            .map(|card| {
                let x = atlas_col(card) * CARD_W;
                let y = atlas_row(card.suit) * CARD_H;
                let sub = image::imageops::crop_imm(&atlas, x, y, CARD_W, CARD_H).to_image();
                ctx.load_texture(format!("card-{card}"), to_color_image(&sub), OPTIONS)
            })
            .collect();
        Textures {
            cards,
            backs: HashMap::new(),
        }
    }

    pub fn card(&self, card: Card) -> TextureId {
        self.cards[card.index() as usize].id()
    }

    /// The texture for a card back, decoded on first use.
    pub fn back(&mut self, ctx: &Context, back: CardBack) -> TextureId {
        self.backs
            .entry(back)
            .or_insert_with(|| {
                let img = decode(back_bytes(back))
                    .unwrap_or_else(|| image::RgbaImage::new(CARD_W, CARD_H));
                ctx.load_texture(format!("back-{}", back.id()), to_color_image(&img), OPTIONS)
            })
            .id()
    }
}

/// The window icon (desktop only).
#[cfg(not(target_arch = "wasm32"))]
pub fn window_icon() -> Option<egui::IconData> {
    let img = decode(include_bytes!(
        "../../../packaging/icons/png/mdhearts-256.png"
    ))?;
    Some(egui::IconData {
        width: img.width(),
        height: img.height(),
        rgba: img.into_raw(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use hearts_core::Rank;

    #[test]
    fn atlas_layout_matches_cards_json() {
        let json: serde_json::Value =
            serde_json::from_str(include_str!("../../../assets/cards.json")).unwrap();
        assert_eq!(json["card_w"], CARD_W);
        assert_eq!(json["card_h"], CARD_H);
        let order: Vec<&str> = json["order"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        for suit in Suit::ALL {
            assert_eq!(
                order[atlas_row(suit) as usize],
                hearts_game::explain::suit_name(suit)
            );
        }
        assert_eq!(atlas_col(Card::new(Rank::Ace, Suit::Clubs)), 0);
        assert_eq!(atlas_col(Card::new(Rank::Two, Suit::Clubs)), 1);
        assert_eq!(atlas_col(Card::new(Rank::King, Suit::Clubs)), 12);
        let atlas = decode(ATLAS).unwrap();
        assert_eq!(atlas.width(), CARD_W * 13);
        assert_eq!(atlas.height(), CARD_H * 4);
    }

    #[test]
    fn every_back_decodes_at_card_size() {
        for back in CardBack::ALL {
            let img = decode(back_bytes(back)).unwrap();
            assert_eq!((img.width(), img.height()), (CARD_W, CARD_H), "{back:?}");
        }
    }
}

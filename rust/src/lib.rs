//! Pixel sprites: 3D bodies drawn as lit pixel art sprites in Godot.
//!
//! Classes registered in Godot:
//! - [`PixelSpriteRenderer`](renderer::PixelSpriteRenderer) node choosing
//!   the bodies, holding the settings and rendering the sprites (see
//!   [`cache`]),
//! - [`PixelSprite`](sprite::PixelSprite) sprite drawing one body,
//! - [`PixelSpriteIcon`](icon::PixelSpriteIcon) one sprite rendered to an
//!   image.

use godot::init::{ExtensionLibrary, gdextension};

mod cache;
mod icon;
pub use icon::PixelSpriteIcon;
mod renderer;
mod skin;
mod sprite;

/// Public for a game's crate linking this one: its extension passes the
/// stages on to this one's `on_stage_init` / `on_stage_deinit`.
pub struct PixelSpritesExtension;

#[gdextension]
unsafe impl ExtensionLibrary for PixelSpritesExtension {}

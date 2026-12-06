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
mod renderer;
mod skin;
mod sprite;

struct PixelSpritesExtension;

#[gdextension]
unsafe impl ExtensionLibrary for PixelSpritesExtension {}

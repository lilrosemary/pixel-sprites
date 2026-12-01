# Pixel sprites

Draws 3D bodies (characters, props) in Godot (4.5+) as lit pixel art
sprites: each body is rendered into a small sprite at a fixed resolution
and shown on a camera facing quad that is lit, shadowed and intersects
the world like the meshes would. Animations and camera rotation are
stepped like frames of pixel art.

Written in Rust with [gdext](https://github.com/godot-rust/gdext). The
crate is in `rust/` (ignored by Godot through `rust/.gdignore`),
`pixel_sprites.gdextension` tells Godot where the built library is. The
two shaders are Godot files next to it.

## Use in a project

1. Copy this directory to `res://addons/pixel_sprites/`.
2. Build the library: `cargo build` in `rust/` (the editor and debug
   exports load the debug build), `cargo build --release` for release
   exports. Other platforms need their Rust target (paths in
   `pixel_sprites.gdextension`). Android: `build_android.sh` builds both
   (arm64-v8a, Android 24+), after a one-time
   `rustup target add aarch64-linux-android`, `cargo install cargo-ndk`
   and with `ANDROID_NDK_HOME` set.
3. Add a `PixelSpriteRenderer` node to the scene and choose the bodies it
   draws: nodes of `target_class` (native class or `class_name`, also
   subclasses) or in `target_group` (default `pixel_sprite`) anywhere
   under the renderer's parent, also those added later.

The renderer adds a `PixelSprite` child to every target. The body is every
`MeshInstance3D` and root `CSGShape3D` under the target, except top level
nodes and nodes of `excluded_classes` (e.g. effects played on a
character). The meshes stay in the tree (they may animate) but aren't
drawn; removing the renderer draws them again.

## Settings

Every property of `PixelSpriteRenderer` can be changed while running (see
the editor's help for each):

| Group | Properties |
|---|---|
| (targets) | `target_class`, `target_group`, `excluded_classes`, `hover` |
| (updates) | `update_interval` (seconds between re-renders of rotated or animated bodies), `update_stagger`, `keep_time` |
| Rendering | `pixels_per_unit`, `view_angles` (0 = exact camera, 8 = like 8-directional sprite sheets), `snap_to_pixels`, `alpha_dither`, `depth_bias` |
| Outline | `outline_color`, `outline_width`, `outline_in_screen_pixels`, `outline_corners`, `outline_tint`, `outline_tint_shade` |
| Edges | `inner_outline`, `depth_edge`, `edge_highlight`, `normal_edge` |
| Light | `light_steps`, `light_dither`, `pixel_light`, `shadow_strength`, `light_ramp`, `self_light`, `rim_color`, `rim_direction` |
| Color | `saturation`, `color_levels`, `palette` |
| Highlight | `highlight_fill`, `highlight_rim`, `highlight_pulse`, `highlight_pulse_speed`, `highlight_whiten` |

## Using the sprites

- `PixelSprite.set_highlight(color)` lights the body (e.g. a selected
  target), alpha is the strength.
- `PixelSprite.intersect_ray(origin, direction)` picks the body by its
  pixels (outline included): distance along the camera ray or `INF`.
  Collision shapes of the body don't match the sprite, use this instead.
- `PixelSprite.hovered(hover)` is emitted when the mouse starts or stops
  hovering the sprite (the nearest one under the mouse, unless the GUI
  takes the mouse motion; off with `hover = false`).
- `PixelSpriteRenderer.get_sprite(target)`, `get_sprites()`,
  `get_hovered()`, `get_cached_sprite_count()`. A target can find its
  sprite through `child_entered_tree` (it's a `PixelSprite` child).

## How it renders

Sprites are cached by pose (scene of the body, camera rotation relative to
it, rounded mesh transforms), shared by all bodies in that pose and kept
`keep_time` after their last use. All sprites requested in a frame are
rendered in one pass into an atlas of two SubViewports: colors lit by
white ambient light only and data (view space normal, depth from the
origin, `pixel_sprite_data.gdshader`). With the RenderingDevice on the main
thread (Forward+ and Mobile renderers, default thread model) the sprites
are copied out on the GPU and their pixels for picking downloaded
asynchronously; otherwise (separate render thread, Compatibility
renderer) the atlas is read back (checked pixel-identical with the
separate render thread; with Compatibility only picking was checked). `pixel_sprite.gdshader` draws the quad:
it writes the body's depth and light position, adds the outline, darkens
pixels behind depth edges, lightens convex edges and posterizes light and
colors. The shadow is cast by a mesh merged from the pose's meshes, so it
changes with the sprite.

The editor reloads the library when it changes (`reloadable`), so
`cargo build` while the editor runs is enough. The renderer does nothing
in the editor.

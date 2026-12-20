# pixel_sprites

A Godot addon (Rust GDExtension, [gdext](https://github.com/godot-rust/gdext))
drawing 3D bodies as pixel art sprites rendered at runtime. Usage and
settings are in `README.md`; this file is for working on the addon itself.

## Where it's used

This repository (`~/projects/pixel_sprites`, local only, no remote yet) is
the original. Projects include it as a git submodule at
`addons/pixel_sprites/`:

- `~/projects/veilways` (`game/addons/pixel_sprites`, Mobile renderer, so
  the GPU copy path; Android). `PixelSpriteRenderer` in `prototype.tscn`
  draws every `Actor`; FX bodies use their own pixel size. Its
  `godot-screenshots` and `godot-benchmark` skills pixel-diff and time the
  sprites against git revisions.
- `~/projects/trap` (`game/godot/addons/pixel_sprites`, Compatibility
  renderer, so atlas pages; browser). Skinned stop-motion chibis,
  `PixelSpriteRenderer` in `levels/test_level.tscn` with `update_interval`
  0, `view_angles` 8, `hover` off. Check it with
  `game/tools/godot/capture.sh --script SCRIPT.gd` there.

A change usually starts in one of the projects' submodule checkouts:

1. Change and commit inside the submodule (it's on a detached HEAD), then
   `git push origin HEAD:master`. The origin is this repository, it
   accepts pushes into its checked-out branch
   (`receive.denyCurrentBranch updateInstead`) while its working tree is
   clean.
2. Commit the new submodule commit in the project
   (`git add game/addons/pixel_sprites`).
3. Update the other project's submodule
   (`git -C <addon dir> pull origin master`, then commit it there) and
   check it still renders the same (both renderer paths matter: GPU copy
   in veilways, pages in trap), or tell the user it's behind.

Git refuses to clone or fetch a submodule from a local path by itself:
pass `-c protocol.file.allow=always` to `git submodule update` and
`git clone --recurse-submodules` (the projects' scripts do).

## Rules

- **No instance uniforms** (`instance uniform`, `set_instance_shader_parameter`)
  for anything there can be more than a few of: the web export's engine
  shaders declare `MAX_GLOBAL_SHADER_UNIFORMS 256`, every instance using
  them takes 16 values, so only the first 16 such instances of the whole
  scene (all addons and the game together) get their values, the others
  read zeros, silently (Godot still reports 4096 slots and no error;
  natively 256 instances work). Use material parameters instead (a
  material per object where needed). Found 2026-12-08: the trap forest
  rendered its tiles black in browsers.
- Standalone: no code or files of any project, projects only configure
  the renderer's exports.
- After Rust changes run `cargo clippy` and `cargo fmt` in `rust/`.
- Android libraries (`rust/target/aarch64-linux-android/`) are built by
  `build_android.sh`, rebuild before exporting whenever the Rust code
  changed.
- Commit messages: imperative subject, wrapped at 72 characters, a few
  blunt bullet points instead of paragraphs.

## Structure

Crate in `rust/` (`.gdignore`d) with `pixel_sprites.gdextension` (copied
into projects using the addon's own library: veilways; trap links the
crate into its own, see the README). Shaders
`pixel_sprite.gdshader` (the quad) and `pixel_sprite_data.gdshader` (data
pass) are Godot files. `PixelSpriteRenderer` (`renderer.rs`, a node) adds
a `PixelSprite` (`sprite.rs`) to every target under its parent, or the
current scene with `global_search` (`search_root`, used both at the start
and by `_on_node_added`) (by class or group `pixel_sprite`, also added
later). All its exports may change
while running (`on_set` marks them, applied in the next `process`).

- A sprite is a camera facing quad through the target's origin showing
  images rendered by the cache (`cache.rs`) at `pixels_per_unit`: colors lit by white
  ambient light only and data (view space normal, depth from the origin).
  All sprites requested in a frame are rendered in one pass into an atlas
  of two persistent SubViewports (each body turned so the fixed camera
  sees it from its pose's camera), then copied on the GPU
  (`RenderingDevice.texture_copy`, called directly as rendering runs on
  the main thread) into the sprite's own textures used through
  `Texture2DRD`; nothing waits for the GPU, the images for picking are
  downloaded asynchronously (`texture_get_data_async`, picking uses the
  previous sprite until then). Without a RenderingDevice on the main
  thread (Compatibility, separate render thread) or with `atlas_pages`
  sprites render into fixed-size atlas pages (`PAGE_WIDTH` x `PAGE_HEIGHT`
  colors above as many data pixels, one SubViewport each) the sprites read
  their region of (shader uniforms `color_origin`, `data_origin`,
  `sprite_size`). Passes fill the open page (`Shelves`) after what's in it,
  then new pages, up to `MAX_PAGES_PER_PASS` in one frame and only while
  the pass's setup stays within `pass_budget_ms` (instances are created
  page by page, later pages go back to the pool, their jobs and moves to
  the queue). Jobs of bodies in the camera's frustum when requested
  (`Job::urgent`, the renderer gives the cache the frustum each frame) go
  first; `get_pending_in_view()` counts them. A scene's start renders all
  its sprites. The pages share their world, so each is drawn at its own x
  offset:
  pages render in a world with `BgMode::KEEP` (the viewport's clear modes
  don't clear then), a page's first pass in one with the clearing
  environment (also clears pooled viewports). A full page is closed, kept
  while a sprite uses it; every cleanup the live sprites of closed pages
  under `MOVE_BELOW` full are moved: copied by `Sprite2D`s in the open
  page's canvas (premultiplied blend over the empty area = exact texels),
  as new entries replacing the old in the cache (`Entry::moved_to`).
  **An entry's images never change or go while anything holds it**: the
  old entry keeps its page until the last sprite switched
  (`PixelSprite::refresh`), entries expire only when the map alone holds
  them, a page is cleared and reused (pool) or freed only once its last
  entry is dropped. So a sprite updated late (or never) shows an old
  image, not another sprite's. A page is
  read back only for picking, when a ray first comes near one of its
  sprites (again after more were added; same image and picks as the GPU
  path). gdext panics on engine calls from other threads, so no Rust code
  may run on the render thread.
- Skinned meshes are posed on the CPU (`skin.rs`: arrays read once per
  mesh, posed by the bind transforms; bone poses are part of the state and
  the pose key). Blend shapes likewise: their arrays are read with the
  mesh's, the instance's weights (part of the state and the pose key) are
  mixed in before skinning, as the renderer does (normalized mode:
  `base * (1 - sum w) + sum w * shape`, shapes absolute; relative mode:
  `base + sum w * shape`); a mesh with only non-zero weights (no skin) is
  posed too. `PixelSprite.invalidate_geometry()` also forces a re-render
  (e.g. equipment attached to the body). When a body is scanned each mesh's parents, casts and
  skin binding (skeleton, bone and bind pose per bind) are kept, so a check
  costs only the transforms, visibility and one call per bone (no signal
  tells a held pose from a new one: Skeleton3D's `pose_updated` fires every
  frame an animation plays). The renderer gets `process_priority` 1000
  (after animations), so with `update_interval` 0 a cached pose shows in
  the frame it's set.
- Compatibility (trap uses it there, for the web): shaders branch on `CURRENT_RENDERER` - depth is
  -1..1, unshaded output isn't converted to sRGB, shadow coordinates are
  per vertex (the engine gets the quad moved in front of the body as
  `VERTEX`, it's drawn at the real position through `POSITION`).
  `get_render_stats()` times each kind of work.
- The quad writes the body's depth and `LIGHT_VERTEX`, so it's lit,
  shadowed and intersects the world like the meshes; it adds the outline
  (empty pixels next to the body), darkens pixels behind depth edges (both
  measured in screen pixels by default, stepping by the UV's screen
  derivatives), lightens convex edges and posterizes light. The shadow is
  cast by a shadow mesh of the shown sprite's pose (its meshes merged into
  one `ArrayMesh`, one surface per material, cached by the meshes alone for
  any camera). Picking snaps the ray to the screen pixel center, as the
  shader decides there.
- The renderer refreshes every sprite each frame (`PixelSprite::refresh`:
  show what was rendered, follow moves and the target's rotation); sprites
  have no `process` of their own, so those of paused or disabled bodies
  keep up (trap's world pause keeps only renderers and models running).
- Sprites are cached by a pose key (scene, meshes, materials, camera rotation relative to the
  target, rounded mesh transforms), shared by all targets in it and kept
  `keep_time` after their last use, then kept in RAM (`RamCache`:
  `ram_cache_mb`, LRU, `ram_keep_time` after the last use; images, shadow
  mesh, the bytes counted are the images, key and shadow mesh estimate):
  `retain` of a stored pose makes a ready entry from it at once on the GPU
  path (`upload_sprite`) or queues a `Move` with `restore` (the images in
  an `ImageTexture`, colors above data) copied into the open page, which
  fills the waiting entry itself. GPU path entries have their images
  (downloaded for picking); in page mode a page is read back once when its
  first sprite expires and all its sprites take their images
  (`read_page_images`; moved entries keep theirs). Sprites of the open page
  don't expire (nothing would be freed, and it would be read back each
  pass). The target's own rotation re-renders at
  once, camera rotation and animations only on `update_sprite` (every
  `update_interval`, optionally staggered, so animations are stepped;
  sprites out of view or hidden wait until they may be seen). An update
  first compares the sprite's state (camera rotation relative to the
  target, settings, drawn meshes with transforms composed of local ones,
  materials) and does nothing while it's equal, so short intervals are
  cheap; the mesh list is rescanned when the renderer sees nodes added or
  removed under the target.
- Every `PixelSprite` has its own quad material
  (`SpriteCache::new_sprite_material`, kept up to date with the style by
  the cache): per-sprite values (highlight, flash, tint, outline, see-through) are
  its parameters, the shown entry's images (textures, rect, depth range,
  atlas origins) are copied onto it (`Entry::apply_to`) when a pose is
  shown and again when the entry's `version` changes (moved to another
  page). Entries have no materials. The data pass gets `depth_range`
  through per-sprite copies of the data materials, freed with the pass.
- Per sprite outline (`PixelSprite.outline_color` / `outline_width`):
  parameters `sprite_outline_*` of the quad shader; an empty pixel
  that isn't the renderer's outline but has a body pixel within that
  outline's width (in sprite pixels) plus the sprite outline's is drawn in
  its color. Nothing is rendered again; `MARGIN` (empty pixels around every
  sprite) has room for the widest outline plus `MAX_SPRITE_OUTLINE_WIDTH`.
- `PixelSpriteIcon` (`icon.rs`, a SubViewport): a whole little scene (own
  world, orthogonal camera, light, its own `PixelSpriteRenderer` copying a
  template's stored properties, drawing only the body through group
  `pixel_sprite_icon`), waits for `PixelSprite.is_current()`, frames the
  camera on `get_sprite_rect()` so sprite pixels land on image pixels,
  reads the viewport back after `frame_post_draw`. Fitting renders once at
  64 pixels per unit, then again at the scale making the sprite rect about
  `MEASURE_PIXELS` big (thin parts vanish at small scales), to measure the
  body's used rect. The final render shows the whole sprite, `_capture`
  cuts the image (centred + `offset`) out of it. Its timeout counts frames
  drawn (`Engine.get_frames_drawn`), not processed.
- Editor: `PixelSpriteRenderer`, `PixelSprite` and `PixelSpriteIcon` are
  `tool` classes so icons render in the editor (a game's editor plugin);
  a renderer does nothing there unless `in_editor` (set by the icon for its
  own renderer), a sprite without a cache neither.
- See-through circle: style parameters like the others, except
  `see_through_origin`, which is meant to be set every frame: its setter
  (and `on_set` skipping it) updates only that parameter on every material
  (`SpriteCache::set_style_value`). Opt-in per sprite by the instance
  uniform `see_through`. Its circle math is the hexworld addon's
  see-through (`tile_material.gdshader`), so a project can drive both with
  the same settings; keep them alike.
- The cache is a plain Rust struct shared (`Rc<RefCell>`) by the renderer
  and its sprites, so sprites never bind the renderer. The renderer calls
  into sprites and adds nodes under a `base_mut()` guard (the tree's
  `node_added` calls back into it).


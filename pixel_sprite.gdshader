// Pixel art sprite of a body (PixelSprite) rendered by PixelSpriteRenderer:
// a camera facing quad through the body's origin showing the color image. It's lit by the world's lights (posterized) with normals
// and positions from the data image and writes the body's depth, so it
// intersects the world and receives shadows as the meshes would. Empty
// pixels next to the body form its outline, pixels behind a depth edge
// inside it are darkened, convex edges lightened. The look parameters are
// set by PixelSpriteRenderer.
shader_type spatial;
render_mode cull_disabled, diffuse_lambert, specular_disabled;

// Opacity of a neighbouring pixel making an empty pixel an outline (keep in
// sync with OUTLINE_ALPHA in rust/src/cache.rs)
const float OUTLINE_ALPHA = 0.5;

// Widest outline in pixels (MAX_OUTLINE_WIDTH in rust/src/cache.rs)
const int MAX_OUTLINE_WIDTH = 3;

const float BAYER_4X4[16] = float[](
	0., 8., 2., 10.,
	12., 4., 14., 6.,
	3., 11., 1., 9.,
	15., 7., 13., 5.
);

// Widest per sprite outline in sprite pixels (keep in sync with
// MAX_SPRITE_OUTLINE_WIDTH in rust/src/cache.rs, the sprites' margin has room
// for it around the widest outline)
const int MAX_SPRITE_OUTLINE_WIDTH = 2;

// Pixels this little above the see-through origin stay (the floor)
const float SEE_THROUGH_FLOOR_MARGIN = 0.01;

const ivec2 NEIGHBOURS[4] = ivec2[](ivec2(1, 0), ivec2(-1, 0), ivec2(0, 1), ivec2(0, -1));

uniform sampler2D color_texture : source_color, filter_nearest;
uniform sampler2D data_texture : filter_nearest;
// The image on the quad: min x, min y, max x, max y in world units relative
// to the body's origin (y up)
uniform vec4 rect;
// Depth stored in the data image is scaled by it
uniform float depth_range = 1.;
uniform float pixels_per_unit = 32.;
// Where the sprite is in the textures (an atlas page holding the color and
// the data image): pixel origin of each image and the sprite's size, zero
// size = the whole textures are the sprite
uniform ivec2 color_origin = ivec2(0);
uniform ivec2 data_origin = ivec2(0);
uniform ivec2 sprite_size = ivec2(0);

group_uniforms rendering;
// Move by whole sprite pixels on a grid fixed in the world
uniform bool snap_to_pixels = false;
// Opacity below 1 is dithered, otherwise cut at a half
uniform bool alpha_dither = true;
// Moves the written depth toward the camera, so the feet aren't hidden by
// the tile they stand on
uniform float depth_bias = 0.03;

group_uniforms outline;
uniform vec4 outline_color : source_color = vec4(0., 0., 0., 1.);
// Pixels, 0 = no outline
uniform int outline_width : hint_range(0, 3) = 1;
// The outline and inner outline (depth edges) are measured in pixels of the
// screen instead of the sprite (as thin as the screen allows at any zoom)
uniform bool outline_in_screen_pixels = true;
// Whether diagonal pixels count (square instead of rounded outline)
uniform bool outline_corners = false;
// Outline colored by the body pixel next to it (selective outline)
uniform float outline_tint : hint_range(0., 1.) = 0.;
// Brightness of the tinted outline relative to the body
uniform float outline_tint_shade : hint_range(0., 1.) = 0.35;

group_uniforms edges;
// How much pixels behind a depth edge inside the body are darkened
uniform float inner_outline : hint_range(0., 1.) = 0.5;
// Depth difference (world units) of neighbouring pixels being an edge
uniform float depth_edge = 0.12;
// How much convex edges between faces are lightened (relative to their
// color)
uniform float edge_highlight : hint_range(0., 2.) = 0.5;
// Difference of normals (1 - dot) of neighbouring pixels being an edge
uniform float normal_edge : hint_range(0., 1.) = 0.3;

group_uniforms light;
// Light levels, 0 = smooth light
uniform float light_steps = 3.;
// Dither between the light levels instead of hard bands
uniform bool light_dither = false;
// Light of a whole sprite pixel computed at its center (shadow edges follow
// sprite pixels)
uniform bool pixel_light = true;
// How much shadows darken the body (only shadows for the directional light)
uniform float shadow_strength : hint_range(0., 1.) = 1.;
// Light level to light color (e.g. hue shifted shadows), used with
// use_light_ramp
uniform sampler2D light_ramp : source_color, repeat_disable;
uniform bool use_light_ramp = false;
// The body's own color added regardless of light
uniform float self_light : hint_range(0., 1.) = 0.;
// Light added on the body's edge on one side, alpha is the strength
uniform vec4 rim_color : source_color = vec4(1., 1., 1., 0.);
// Side of the rim light in sprite pixels (y down)
uniform ivec2 rim_direction = ivec2(0, -1);

group_uniforms color;
uniform float saturation : hint_range(0., 2.) = 1.;
// Levels of each color channel, 0 = no posterization
uniform float color_levels = 0.;
// Colors snapped to the nearest of the first row of the palette image, used
// with use_palette
uniform sampler2D palette : source_color, filter_nearest;
uniform bool use_palette = false;

group_uniforms highlight;
// See PixelSprite.set_highlight
uniform vec4 highlight_color : source_color = vec4(0.);
uniform float highlight_fill : hint_range(0., 1.) = 0.25;
uniform float highlight_rim : hint_range(0., 1.) = 0.75;
uniform float highlight_pulse : hint_range(0., 1.) = 0.35;
uniform float highlight_pulse_speed = 4.;
uniform float highlight_whiten : hint_range(0., 1.) = 0.5;

group_uniforms flash;
// Per sprite (PixelSprite.set_flash): a flat color over the body and its
// outline (not the sprite's own outline), its alpha being the opacity
uniform vec4 flash_color : source_color = vec4(0.);

group_uniforms sprite_outline;
// Per sprite (PixelSprite.outline_*): a second outline around the body's
// outline (e.g. a selected target), in sprite pixels, its alpha dithering it,
// transparent = none. Not affected by the highlight, tint or color settings.
uniform vec4 sprite_outline_color : source_color = vec4(0.);
uniform int sprite_outline_width = 1;

group_uniforms tint;
// Per sprite (PixelSprite.tint_*): color blended over the body as a gradient
// across the sprite, from full strength (alpha) on the side `tint_angle`
// points to (radians, screen space, 0 = right, PI / 2 = up) to none on the
// opposite side; `tint_mode`: 0 multiply, 1 overlay, 2 screen, 3 soft light,
// 4 color (the tint's hue and saturation, the body's luminosity)
uniform vec4 tint_color : source_color = vec4(0.);
uniform float tint_angle = 1.5707964;
uniform int tint_mode = 0;

group_uniforms see_through;
// See-through circle (PixelSpriteRenderer.see_through_*): pixels of sprites
// with PixelSprite.see_through higher than see_through_origin (a floor point,
// e.g. under the player) and in front of the circle's center
// (see_through_center_height above the origin) fade out within
// see_through_radius around the center on screen (world units at its depth)
// down to see_through_opacity, dithered in sprite pixels
uniform bool see_through = false;
uniform bool see_through_enabled = false;
uniform vec3 see_through_origin;
uniform float see_through_radius = 0.9;
uniform float see_through_center_height = 0.4;
uniform float see_through_opacity = 0.2;
// Outer part of the radius the fade spans
uniform float see_through_edge = 0.35;
// Opacity by distance from the center over the radius (0 to 1), baked from
// a Curve, replaces see_through_opacity and see_through_edge when used.
uniform sampler2D see_through_curve : filter_linear, repeat_disable;
uniform bool use_see_through_curve = false;

// Position on the quad relative to the body's origin
varying vec2 v_pos;
// Sprite pixel of the fragment, for dithering the light
varying vec2 v_cell;

#if CURRENT_RENDERER == RENDERER_COMPATIBILITY
// Compatibility computes shadow coordinates per vertex, so LIGHT_VERTEX
// can't move them: the engine gets the quad moved in front of the body
// (VERTEX, outside the body's own shadow, see vertex()), it's drawn at its
// real view space position kept here
varying vec3 v_view;
#define QUAD_VERTEX v_view
#else
#define QUAD_VERTEX VERTEX
#endif


// Threshold of the ordered dither in given pixel cell, from 0 to 1
float dither_threshold(vec2 cell) {
	ivec2 c = ivec2(mod(cell, 4.));
	return (BAYER_4X4[c.y * 4 + c.x] + 0.5) / 16.;
}


// Whether a pixel of given opacity is drawn in given pixel cell
bool dither(float alpha, vec2 cell) {
	return alpha > dither_threshold(cell);
}


// Light posterized into `steps` levels, dithered between the two nearest
// ones
float dithered_steps(float light, float steps, vec2 cell) {
	float scaled = light * steps;
	float level = floor(scaled);
	return (level + step(dither_threshold(cell), scaled - level)) / steps;
}


ivec2 sprite_pixels() {
	return sprite_size.x > 0 ? sprite_size : textureSize(color_texture, 0);
}


bool outside(ivec2 px) {
	return any(lessThan(px, ivec2(0))) || any(greaterThanEqual(px, sprite_pixels()));
}


vec4 fetch_color(ivec2 px) {
	return outside(px) ? vec4(0.) : texelFetch(color_texture, color_origin + px, 0);
}


vec4 fetch_data(ivec2 px) {
	return outside(px) ? vec4(0.) : texelFetch(data_texture, data_origin + px, 0);
}


// Depth of a data pixel toward the camera from the body's origin
float data_depth(vec4 data) {
	return data.a > 0.5 ? (data.b * 2. - 1.) * depth_range : 0.;
}


bool data_unshaded(vec4 data) {
	return data.a < 0.5 || (data.r < 0.02 && data.g < 0.02);
}


vec3 data_normal(vec4 data) {
	vec2 xy = data.rg * 2. - 1.;
	return vec3(xy, sqrt(max(0., 1. - dot(xy, xy))));
}


vec3 to_srgb(vec3 c) {
	return mix(1.055 * pow(c, vec3(1. / 2.4)) - 0.055, c * 12.92, lessThan(c, vec3(0.0031308)));
}


vec3 to_linear(vec3 c) {
	return mix(pow((c + 0.055) / 1.055, vec3(2.4)), c / 12.92, lessThan(c, vec3(0.04045)));
}


// The sprite's tint gradient blended over a body color at sprite pixel px
// (in sRGB, like a paint program's blend modes)
vec3 tint(vec3 albedo, ivec2 px, ivec2 size) {
	if (tint_color.a <= 0.) {
		return albedo;
	}
	vec2 dir = vec2(cos(tint_angle), -sin(tint_angle));
	vec2 uv = (vec2(px) + 0.5) / vec2(size) - 0.5;
	float along = dot(uv, dir) / (0.5 * (abs(dir.x) + abs(dir.y)));
	float amount = clamp(0.5 + 0.5 * along, 0., 1.) * tint_color.a;
	vec3 c = to_srgb(clamp(albedo, 0., 1.));
	vec3 t = to_srgb(tint_color.rgb);
	vec3 blended;
	if (tint_mode == 1) {
		blended = mix(2. * c * t, 1. - 2. * (1. - c) * (1. - t), step(0.5, c));
	} else if (tint_mode == 2) {
		blended = 1. - (1. - c) * (1. - t);
	} else if (tint_mode == 3) {
		blended = (1. - 2. * t) * c * c + 2. * t * c;
	} else if (tint_mode == 4) {
		// W3C "color" blend: SetLum(tint, Lum(body)), clipped into gamut
		const vec3 LUM = vec3(0.3, 0.59, 0.11);
		float l = dot(c, LUM);
		blended = t + (l - dot(t, LUM));
		float lum = dot(blended, LUM);
		float lo = min(blended.r, min(blended.g, blended.b));
		float hi = max(blended.r, max(blended.g, blended.b));
		if (lo < 0.) {
			blended = lum + (blended - lum) * lum / max(lum - lo, 1e-5);
		}
		if (hi > 1.) {
			blended = lum + (blended - lum) * (1. - lum) / max(hi - lum, 1e-5);
		}
	} else {
		blended = c * t;
	}
	return to_linear(mix(c, blended, amount));
}

// Opacity at `distance` from the see-through circle's center, 1 outside.
float see_through_opacity_at(float distance) {
	if (distance >= see_through_radius) {
		return 1.;
	}
	if (use_see_through_curve) {
		// texel centers, so 0 and 1 hit the curve's ends
		float x = distance / see_through_radius;
		float width = float(textureSize(see_through_curve, 0).x);
		return texture(see_through_curve, vec2((x * (width - 1.) + 0.5) / width, 0.5)).r;
	}
	float fade = 1. - smoothstep(see_through_radius * (1. - see_through_edge), see_through_radius, distance);
	return mix(1., see_through_opacity, fade);
}

// Opacity of a sprite pixel at view space `surface` (drawn on the quad at
// `quad`) in the see-through circle, 1 outside it
float see_through_alpha(vec3 surface, vec3 quad, mat4 view, mat4 inv_view, mat4 projection) {
	vec3 world = (inv_view * vec4(surface, 1.)).xyz;
	if (world.y <= see_through_origin.y + SEE_THROUGH_FLOOR_MARGIN) {
		return 1.;
	}
	vec3 center = (view * vec4(see_through_origin + vec3(0., see_through_center_height, 0.), 1.)).xyz;
	// only what's in front of the center hides it
	if (surface.z <= center.z) {
		return 1.;
	}
	vec4 frag_clip = projection * vec4(quad, 1.);
	vec4 center_clip = projection * vec4(center, 1.);
	// screen offset converted to world units at the center's depth, works
	// for both orthogonal and perspective projection
	vec2 ndc_offset = frag_clip.xy / frag_clip.w - center_clip.xy / center_clip.w;
	vec2 offset = ndc_offset * center_clip.w / vec2(projection[0][0], projection[1][1]);
	return see_through_opacity_at(length(offset));
}


// Saturation, palette and posterization applied to a body color
vec3 stylize(vec3 albedo) {
	vec3 c = to_srgb(clamp(albedo, 0., 1.));
	c = clamp(mix(vec3(dot(c, vec3(0.299, 0.587, 0.114))), c, saturation), 0., 1.);
	if (use_palette) {
		vec3 best = c;
		float best_distance = 1e9;
		int count = textureSize(palette, 0).x;
		for (int i = 0; i < count; i++) {
			vec3 candidate = to_srgb(texelFetch(palette, ivec2(i, 0), 0).rgb);
			vec3 d = (candidate - c) * vec3(0.3, 0.59, 0.11);
			float distance = dot(d, d);
			if (distance < best_distance) {
				best_distance = distance;
				best = candidate;
			}
		}
		c = best;
	} else if (color_levels > 1.) {
		c = floor(c * (color_levels - 1.) + 0.5) / (color_levels - 1.);
	}
	return to_linear(c);
}


// Sprite pixel `offset` outline pixels away from the fragment at `uv` (in
// sprite pixel `px`), an outline pixel being `step` of the UV in screen
// pixels
ivec2 outline_texel(vec2 uv, ivec2 px, ivec2 offset, vec2 step, ivec2 size) {
	if (outline_in_screen_pixels) {
		return ivec2(floor((uv + vec2(offset) * step) * vec2(size)));
	}
	return px + offset;
}


void vertex() {
	// billboard through the body's origin
	vec3 origin = MODEL_MATRIX[3].xyz;
	if (snap_to_pixels) {
		vec3 right = INV_VIEW_MATRIX[0].xyz;
		vec3 up = INV_VIEW_MATRIX[1].xyz;
		vec2 plane = vec2(dot(origin, right), dot(origin, up));
		vec2 snapped = round(plane * pixels_per_unit) / pixels_per_unit;
		origin += right * (snapped.x - plane.x) + up * (snapped.y - plane.y);
	}
	MODELVIEW_MATRIX = VIEW_MATRIX * mat4(INV_VIEW_MATRIX[0], INV_VIEW_MATRIX[1], INV_VIEW_MATRIX[2], vec4(origin, 1.));
	MODELVIEW_NORMAL_MATRIX = mat3(1.);
	vec2 pos = mix(rect.xy, rect.zw, VERTEX.xy + 0.5);
	UV = vec2(pos.x - rect.x, rect.w - pos.y) / (rect.zw - rect.xy);
	v_pos = pos;
	VERTEX = vec3(pos, 0.);
	NORMAL = vec3(0., 0., 1.);
#if CURRENT_RENDERER == RENDERER_COMPATIBILITY
	v_view = (MODELVIEW_MATRIX * vec4(VERTEX, 1.)).xyz;
	POSITION = PROJECTION_MATRIX * vec4(v_view, 1.);
	// the model's z is the view's: toward the camera
	VERTEX.z = depth_range;
#endif
}


void fragment() {
	ivec2 size = sprite_pixels();
	ivec2 px = ivec2(floor(UV * vec2(size)));
	// UV of a screen pixel (the quad faces the camera), before any discard
	vec2 screen_step = abs(vec2(dFdx(UV).x, dFdy(UV).y));
	v_cell = vec2(px);
	vec4 color = fetch_color(px);
	vec4 data = fetch_data(px);
	vec3 albedo = vec3(0.);
	vec3 emission = vec3(0.);
	vec3 normal = vec3(0., 0., 1.);
	bool lit = false;
	float flash = flash_color.a;
	float depth = -depth_range;
	if (color.a <= 0.) {
		// outline: the nearest body pixel within the outline's width
		int nearest = outline_width + 1;
		vec3 body = vec3(0.);
		for (int y = -outline_width; y <= outline_width; y++) {
			for (int x = -outline_width; x <= outline_width; x++) {
				int distance = outline_corners ? max(abs(x), abs(y)) : abs(x) + abs(y);
				if (distance == 0 || distance > outline_width) {
					continue;
				}
				ivec2 other_px = outline_texel(UV, px, ivec2(x, y), screen_step, size);
				vec4 other = fetch_color(other_px);
				if (other.a > OUTLINE_ALPHA) {
					depth = max(depth, data_depth(fetch_data(other_px)));
					if (distance < nearest) {
						nearest = distance;
						body = other.rgb / other.a;
					}
				}
			}
		}
		if (nearest > outline_width) {
			// the sprite's own outline around that: body pixels within its
			// width plus the outline's (in sprite pixels)
			if (sprite_outline_color.a <= 0.) {
				discard;
			}
			int inner = outline_width;
			if (outline_in_screen_pixels) {
				vec2 per_pixel = screen_step * vec2(size);
				inner = int(ceil(float(outline_width) * max(per_pixel.x, per_pixel.y) - 0.001));
			}
			int reach = min(inner, MAX_OUTLINE_WIDTH) + clamp(sprite_outline_width, 0, MAX_SPRITE_OUTLINE_WIDTH);
			bool found = false;
			for (int y = -reach; y <= reach; y++) {
				for (int x = -reach; x <= reach; x++) {
					int distance = outline_corners ? max(abs(x), abs(y)) : abs(x) + abs(y);
					if (distance == 0 || distance > reach) {
						continue;
					}
					ivec2 other_px = px + ivec2(x, y);
					if (fetch_color(other_px).a > OUTLINE_ALPHA) {
						found = true;
						depth = max(depth, data_depth(fetch_data(other_px)));
					}
				}
			}
			if (!found || !dither(sprite_outline_color.a, vec2(px))) {
				discard;
			}
			emission = sprite_outline_color.rgb;
			flash = 0.;
		} else {
			vec3 outline = mix(outline_color.rgb, stylize(tint(body, px, size)) * outline_tint_shade, outline_tint);
			float alpha = mix(outline_color.a, 1., highlight_color.a);
			if (!dither(alpha, outline_in_screen_pixels ? FRAGCOORD.xy : vec2(px))) {
				discard;
			}
			emission = mix(outline, highlight_color.rgb, highlight_color.a);
		}
	} else {
		if (alpha_dither ? !dither(color.a, vec2(px)) : color.a < 0.5) {
			discard;
		}
		// transparent surfaces were blended over the empty background
		albedo = color.rgb / color.a;
		depth = data_depth(data);
		lit = !data_unshaded(data);
		if (lit) {
			normal = data_normal(data);
		}
		bool silhouette = false;
		bool behind_edge = false;
		bool convex = false;
		for (int i = 0; i < 4; i++) {
			if (fetch_color(px + NEIGHBOURS[i]).a <= 0.) {
				silhouette = true;
				continue;
			}
			vec4 other = fetch_data(px + NEIGHBOURS[i]);
			float other_depth = data_depth(other);
			if (other_depth - depth > depth_edge) {
				// see below
			} else if (lit && !data_unshaded(other) && abs(other_depth - depth) <= depth_edge) {
				vec3 other_normal = data_normal(other);
				// the edge is drawn on the face turned more to the camera
				convex = convex || (dot(normal, other_normal) < 1. - normal_edge && normal.z >= other_normal.z);
			}
		}
		// behind a closer neighbour (one outline pixel away)
		for (int i = 0; i < 4; i++) {
			ivec2 other_px = outline_texel(UV, px, NEIGHBOURS[i], screen_step, size);
			if (other_px != px && fetch_color(other_px).a > 0.
					&& data_depth(fetch_data(other_px)) - depth > depth_edge) {
				behind_edge = true;
			}
		}
		if (behind_edge) {
			albedo *= 1. - inner_outline;
		} else if (convex) {
			albedo = min(albedo * (1. + edge_highlight), vec3(1.));
		}
		albedo = stylize(tint(albedo, px, size));
		if (rim_color.a > 0. && fetch_color(px + rim_direction).a <= 0.) {
			emission += rim_color.rgb * rim_color.a;
		}
		if (lit) {
			emission += albedo * self_light;
		}
		float rim = silhouette ? highlight_rim : 0.;
		float light = highlight_fill * (1. + sin(TIME * highlight_pulse_speed) * highlight_pulse) + rim;
		// perceived brightness to the linear light being added
		light *= light * highlight_color.a;
		emission += mix(highlight_color.rgb, vec3(1.), silhouette ? highlight_whiten : 0.) * light;
	}
	if (lit) {
		ALBEDO = albedo * (1. - flash);
	} else {
		ALBEDO = vec3(0.);
		emission += albedo;
	}
	// unlit, so it shows the same in the dark
	EMISSION = mix(emission, flash_color.rgb, flash);
	NORMAL = normal;
	vec3 surface = QUAD_VERTEX + vec3(0., 0., depth);
	if (see_through && see_through_enabled && !IN_SHADOW_PASS) {
		float alpha = see_through_alpha(surface, QUAD_VERTEX, VIEW_MATRIX, INV_VIEW_MATRIX, PROJECTION_MATRIX);
		if (alpha < 1. && !dither(alpha, vec2(px))) {
			discard;
		}
	}
	if (pixel_light) {
		vec2 center = vec2(
			rect.x + (float(px.x) + 0.5) / pixels_per_unit,
			rect.w - (float(px.y) + 0.5) / pixels_per_unit);
		LIGHT_VERTEX = QUAD_VERTEX + vec3(center - v_pos, depth);
	} else {
		LIGHT_VERTEX = surface;
	}
	vec4 clip = PROJECTION_MATRIX * vec4(surface + vec3(0., 0., depth_bias), 1.);
#if CURRENT_RENDERER == RENDERER_COMPATIBILITY
	// OpenGL's normalized depth is -1 to 1, the depth buffer's 0 to 1
	DEPTH = clip.z / clip.w * 0.5 + 0.5;
#else
	DEPTH = clip.z / clip.w;
#endif
}


void light() {
	float light = clamp(dot(NORMAL, LIGHT), 0., 1.) * mix(1., ATTENUATION, shadow_strength);
	if (light_steps > 0.) {
		light = light_dither ? dithered_steps(light, light_steps, v_cell) : floor(light * light_steps + 0.5) / light_steps;
	}
	vec3 shade = use_light_ramp ? texture(light_ramp, vec2(light, 0.5)).rgb : vec3(light);
	DIFFUSE_LIGHT += shade * LIGHT_COLOR / PI;
}

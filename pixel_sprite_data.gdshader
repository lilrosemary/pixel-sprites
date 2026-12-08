// Data pass of PixelSpriteRenderer: instead of colors, a body's surface is
// written as data read by pixel_sprite.gdshader - view space normal (RG,
// zero for unshaded surfaces, which aren't lit), depth relative to the
// body's origin (B, scaled by depth_range). The values are encoded so the
// viewport's conversion to sRGB turns them back into the stored bytes
// (Compatibility doesn't convert this output).
shader_type spatial;
render_mode unshaded, cull_back, shadows_disabled, fog_disabled;

// 0 = lit surface, 1 = unshaded surface, 2 = not drawn (transparent)
uniform int kind = 0;

// Biggest distance of the body from the body's origin along the view.
// A material parameter (a material per sprite in a pass), not an instance
// uniform: every instance using them takes 16 slots of a buffer the web
// export's shaders read only 256 of (16 instances in the whole scene, the
// others read zeros; natively 4096 slots).
uniform float depth_range = 1.;


vec3 srgb_to_linear(vec3 c) {
	return mix(pow((c + 0.055) / 1.055, vec3(2.4)), c / 12.92, lessThan(c, vec3(0.04045)));
}


void fragment() {
	if (kind == 2) {
		discard;
	}
	float origin_z = (VIEW_MATRIX * vec4(0., 0., 0., 1.)).z;
	float depth = clamp((VERTEX.z - origin_z) / depth_range * 0.5 + 0.5, 0., 1.);
	vec2 normal = kind == 1 ? vec2(0.) : normalize(NORMAL).xy * 0.5 + 0.5;
#if CURRENT_RENDERER == RENDERER_COMPATIBILITY
	// written as they are (no conversion of unshaded output to sRGB)
	ALBEDO = vec3(normal, depth);
#else
	ALBEDO = srgb_to_linear(vec3(normal, depth));
#endif
}

// Draws an `art::Frame`. One source for both platforms: each backend puts a short header in front
// that defines ARGS, U(field), FRAC and lerp for its own shading language. `art::shader` replaces
// WAVES and LAYERS with one call per shape, so the GPU never loops or decides anything per pixel.

// Height of a wavy line at x.
float wave(float x, float4 m, float4 n, float phase2) {
    return m.z + n.y * x + m.w * (sin(x * n.x + m.y) + 0.35 * sin(x * n.x * 2.1 + phase2));
}

// All wavy lines at one x. Worked out at a few hundred points across the screen and interpolated
// in between, which saves several sines for each of millions of pixels.
float4 waves(float x ARGS) {
    float4 w = float4(0.0, 0.0, 0.0, 0.0);
    WAVES
    return w;
}

// Arguments as in `art::Frame`: m = kind x y a, n = b tilt thick alpha.
float3 blob(float3 c, float2 p, float px, float line_y, float4 m, float4 n, float3 top, float3 bottom) {
    float2 e = (p - m.yz) / float2(m.w, n.x);
    float k = saturate(1.0 - dot(e, e));
    return lerp(c, top, k * k * n.w);
}
float3 disc(float3 c, float2 p, float px, float line_y, float4 m, float4 n, float3 top, float3 bottom) {
    float2 d = p - m.yz;
    float size2 = 0.5 / m.w;
    float edge = (m.w * m.w - dot(d, d)) * size2; // distance to the edge, exact at the edge
    return lerp(c, lerp(top, bottom, saturate(d.y * size2 + 0.5)), saturate(edge / (1.25 * px) + 0.5) * n.w);
}
float3 ring(float3 c, float2 p, float px, float unused, float4 m, float4 n, float3 top, float3 bottom) {
    float2 d = p - m.yz;
    float q = dot(d, d);
    float inner = m.w - n.z;
    float edge = min((m.w * m.w - q) / (2.0 * m.w), (q - inner * inner) / (2.0 * inner));
    return lerp(c, lerp(top, bottom, saturate(d.y / (2.0 * m.w) + 0.5)), saturate(edge / (1.25 * px) + 0.5) * n.w);
}
// Turned by an angle with sine n.y.
float3 bar(float3 c, float2 p, float px, float cosine, float4 m, float4 n, float3 top, float3 bottom) {
    float2 d = p - m.yz;
    float2 l = float2(d.x * cosine + d.y * n.y, d.y * cosine - d.x * n.y);
    float2 q = abs(l) - float2(m.w, n.x) + n.z;
    float edge = q.x > 0.0 && q.y > 0.0 ? (n.z * n.z - dot(q, q)) / (2.0 * n.z) : n.z - max(q.x, q.y);
    return lerp(c, lerp(top, bottom, saturate(l.y / (2.0 * n.x) + 0.5)), saturate(edge / (1.25 * px) + 0.5) * n.w);
}
float3 hill(float3 c, float2 p, float px, float line_y, float4 m, float4 n, float3 top, float3 bottom) {
    float w = p.y - line_y;
    return lerp(c, lerp(top, bottom, saturate(w / 0.35)), saturate(w / (1.5 * px) + 0.5) * n.w);
}
float3 ribbon(float3 c, float2 p, float px, float line_y, float4 m, float4 n, float3 top, float3 bottom) {
    float w = p.y - line_y;
    float k = saturate(1.0 - w / n.z);
    return lerp(c, top, k * k * saturate(w * sign(n.z) / (1.5 * px) + 0.5) * n.w);
}

float3 shade(float2 pos, float4 lines ARGS) {
    float px = 1.0 / U(size).y;
    float2 p = float2((pos.x - U(size).x * 0.5) * px, pos.y * px);
    float3 c = p.y < 0.5 ? lerp(U(back)[0].rgb, U(back)[1].rgb, p.y * 2.0)
                         : lerp(U(back)[1].rgb, U(back)[2].rgb, p.y * 2.0 - 1.0);
    LAYERS
    // A pinch of noise hides the banding that smooth gradients otherwise show.
    float grain = FRAC(52.9829189 * FRAC(dot(floor(pos), float2(0.06711056, 0.00583715))));
    return (c + grain - 0.5) / 255.0;
}

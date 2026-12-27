// Puts one picture of the video together: rectangles from the back to the front, all in one go.
// Runs once for brightness and once for colour (at half the size), or once for RGB in the preview.

struct Quad {
    float4 at;     // centre and half size on the video, in pixels
    float4 from;   // the part it shows: left, top, width, height in pixels of its picture; see `paint` for others
    float4 colour; // not multiplied with its alpha
    float corner, soft, width, extra; // round corner; soft edge; width of an outline (0: filled)
    uint kind, flags;
    uint2 version;
};

StructuredBuffer<Quad> quads : register(t0); // the first one only tells where the screen lies
Texture2D screen : register(t1);
Texture2D atlas : register(t2);
Texture2D haze : register(t3);               // the screen out of focus, 16 times smaller
Texture2D live[6] : register(t4);            // camera, video, web page and other pictures of their own
SamplerState smooth_edge : register(s0);

cbuffer Plane : register(b0) {
    row_major float3x4 turn; // colours of this plane; the last column goes with alpha
    float2 size;             // of the video
    float2 pace;             // pixels of the video per pixel of this plane; where a sample lies next to that
};

struct Corner {
    float4 at : SV_Position;
    nointerpolation uint i : I;
};

Corner vs(uint corner : SV_VertexID, uint i : SV_InstanceID) {
    Quad q = quads[i + 1];
    float2 side = float2(corner & 1, corner >> 1) * 2 - 1;
    float2 p = q.at.xy + side * (q.at.zw + q.soft + pace.x);
    Corner c;
    c.at = float4(p / size * float2(2, -2) + float2(-1, 1), 0, 1);
    c.i = i + 1;
    return c;
}

// Distance to the edge of a rectangle with round corners, negative inside.
float edge(float2 p, float2 half_size, float corner) {
    float2 d = abs(p) - half_size + corner;
    return length(max(d, 0)) + min(max(d.x, d.y), 0) - corner;
}

float4 at(Texture2D t, float2 p) {
    float2 s;
    t.GetDimensions(s.x, s.y);
    return t.SampleLevel(smooth_edge, p / s, 0);
}

// `scale`: pixels of the picture per pixel of the video.
float4 take(Texture2D t, float2 p, float2 scale) {
    [branch] if (pace.x == 1 && all(scale < 1.01)) return at(t, p);
    float2 o = scale * pace.x * 0.25;
    return (at(t, p + o) + at(t, p - o) + at(t, p + float2(o.x, -o.y)) + at(t, p + float2(-o.x, o.y))) * 0.25;
}

// Catmull-Rom: enlarged letters stay sharp.
float4 enlarge(Texture2D t, float2 p) {
    float2 c = floor(p - 0.5) + 0.5, f = p - c;
    float2 a = f * (-0.5 + f * (1 - 0.5 * f)), d = f * f * (-0.5 + 0.5 * f);
    float2 b = 1 + f * f * (-2.5 + 1.5 * f), e = f * (0.5 + f * (2 - 1.5 * f)), m = b + e;
    float2 l = c - 1, r = c + 2;
    c += e / m;
    return saturate((at(t, l) * a.x + at(t, float2(c.x, l.y)) * m.x + at(t, float2(r.x, l.y)) * d.x) * a.y
        + (at(t, float2(l.x, c.y)) * a.x + at(t, c) * m.x + at(t, float2(r.x, c.y)) * d.x) * m.y
        + (at(t, float2(l.x, r.y)) * a.x + at(t, float2(c.x, r.y)) * m.x + at(t, r) * d.x) * d.y);
}

// The hazy screen without a trace of its few pixels (B-spline).
float4 hazy(float2 p) {
    p /= 16;
    float2 c = floor(p - 0.5) + 0.5, f = p - c, g = 1 - f;
    float2 a = g * g * g / 6, b = 2.0 / 3 - 0.5 * f * f * (2 - f), d = f * f * f / 6;
    float2 e = 1 - a - b - d, l = c - 1 + b / (a + b), r = c + 1 + d / (e + d);
    a += b;
    return (at(haze, l) * a.x + at(haze, float2(r.x, l.y)) * (1 - a.x)) * a.y
        + (at(haze, float2(l.x, r.y)) * a.x + at(haze, r) * (1 - a.x)) * (1 - a.y);
}

float2 tint(float3 c) {
    return float2(dot(c, float3(-0.1146, -0.3854, 0.5)), dot(c, float3(0.5, -0.4542, -0.0458)));
}

float4 paint(Quad q, float2 p, float2 on_video) {
    float2 share = p / q.at.zw * 0.5 + 0.5, scale = abs(q.from.zw) / (2 * q.at.zw), t = q.from.xy + share * q.from.zw;
    float4 c = q.colour;
    [branch] switch (q.kind) {
    case 1: // the screen
        [branch] if (pace.x == 1 && scale.x < 0.99) c.rgb = enlarge(screen, t).rgb;
        else c.rgb = take(screen, t, scale).rgb;
        break;
    case 2: // a drawing; already multiplied with its alpha
        return take(atlas, t, scale) * q.colour.a;
    case 3: { // a moving picture, multiplied as well; `flags` says which and whether all of it is solid, `extra` how much of `colour` is taken out
        float4 m = 0;
        [branch] switch (q.flags >> 8) {
        case 0: m = take(live[0], t, scale); break;
        case 1: m = take(live[1], t, scale); break;
        case 2: m = take(live[2], t, scale); break;
        case 3: m = take(live[3], t, scale); break;
        case 4: m = take(live[4], t, scale); break;
        case 5: m = take(live[5], t, scale); break;
        }
        if (q.flags & 2) m.a = 1;
        if (q.extra > 0) {
            float far = distance(tint(m.rgb), tint(q.colour.rgb));
            m *= smoothstep(q.extra * 0.6, q.extra, far);
            // What is left of the green light at the edges.
            m.g = min(m.g, lerp(max(m.r, m.b), m.g, saturate(far / q.extra - 1)));
        }
        return m * q.colour.a;
    }
    case 4: // the screen out of focus, in blocks if `extra` says how big
        [flatten] if (q.extra > 0) t = (floor(t / q.extra) + 0.5) * q.extra;
        c.rgb *= hazy(t).rgb;
        break;
    case 5: // dark except around a point: `from` is its place, its size and its soft edge
        c.a *= smoothstep(q.from.z, q.from.z + q.from.w, distance(on_video, q.from.xy));
        break;
    case 6: // blends into `from`
        c.rgb = lerp(c.rgb, q.from.rgb, dot(share, 0.5));
        break;
    }
    return float4(c.rgb * c.a, c.a);
}

float4 ps(Corner v) : SV_Target {
    Quad q = quads[v.i];
    float2 on_video = v.at.xy * pace.x + float2(pace.y, 0), p = on_video - q.at.xy;
    // The first column of colours begins a little outside, where there is no edge.
    float2 inside = max(on_video, pace.x * 0.5);
    float far = edge(inside - q.at.xy, q.at.zw, q.corner);
    float cover = q.soft > 0 ? 1 - smoothstep(-q.soft, q.soft, far) : saturate(0.5 - far / pace.x);
    if (q.width > 0) cover *= saturate(0.5 + (far + q.width) / pace.x);
    if (q.flags & 1) { // lies on the screen, so it ends where the screen ends
        Quad s = quads[0];
        cover *= saturate(0.5 - edge(inside - s.at.xy, s.at.zw, s.corner) / pace.x);
    }
    if (cover <= 0) discard;
    float4 c = paint(q, p, on_video) * cover;
    return float4(mul(turn, c), c.a);
}

// ---- the screen and nothing else, pixel by pixel ----

float4 all_vs(uint i : SV_VertexID) : SV_Position {
    return float4(i == 1 ? 3 : -1, i == 2 ? -3 : 1, 0, 1);
}

float4 plain_ps(float4 p : SV_Position) : SV_Target {
    float3 c;
    [branch] if (pace.x == 1) c = screen.Load(int3(p.xy, 0)).rgb;
    // Colour belongs to the left one of two pixels: a quarter, a half, a quarter.
    else c = (at(screen, p.xy * 2 - float2(1, 0)).rgb + at(screen, p.xy * 2).rgb) * 0.5;
    // Windows have a rim that can be seen through. It is black.
    return float4(mul(turn, float4(c, 1)), 1);
}

// ---- the hazy screen, in four steps ----

float4 quarter_ps(float4 p : SV_Position) : SV_Target {
    float2 c = p.xy * 4;
    return (at(screen, c - 1) + at(screen, c + 1) + at(screen, c + float2(1, -1)) + at(screen, c + float2(-1, 1))) * 0.25;
}

float4 spread(float2 p, float2 way) {
    float4 sum = 0;
    [unroll] for (int i = -4; i <= 4; i++) sum += at(screen, p + way * i) * exp(-i * i / 8.0);
    return sum / sum.a;
}

float4 across_ps(float4 p : SV_Position) : SV_Target { return spread(p.xy, float2(1, 0)); }
float4 down_ps(float4 p : SV_Position) : SV_Target { return spread(p.xy, float2(0, 1)); }

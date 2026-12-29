// Colour conversion done by us rather than the driver's video processor, whose matrix, range and
// filtering vary by vendor. Output is BT.709 limited range, 4:2:0 with left-sited chroma, which is
// what the file's metadata says and what editors and YouTube expect.
Texture2D<float4> src : register(t0);
cbuffer C : register(b0) { float2 srcSize; float2 dstSize; };

float4 vs(uint id : SV_VertexID) : SV_Position {
    return float4(id == 1 ? 3 : -1, id == 2 ? -3 : 1, 0, 1);
}

float3 px(int2 p) { return src.Load(int3(clamp(p, int2(0, 0), int2(srcSize) - 1), 0)).rgb; }

float ps_y(float4 pos : SV_Position) : SV_Target {
    float y = dot(px(int2(pos.xy)), float3(0.2126, 0.7152, 0.0722));
    return (16.0 + 219.0 * y) / 255.0;
}

float2 ps_uv(float4 pos : SV_Position) : SV_Target {
    int2 p = int2(pos.xy) * 2;
    float3 c = 0;
    [unroll] for (int j = 0; j < 2; j++)
        c += px(p + int2(-1, j)) + 2 * px(p + int2(0, j)) + px(p + int2(1, j));
    c /= 8;
    float y = dot(c, float3(0.2126, 0.7152, 0.0722));
    return (128.0 + 224.0 * float2((c.b - y) / 1.8556, (c.r - y) / 1.5748)) / 255.0;
}

float cubic(float x) { // Catmull-Rom: sharp without heavy ringing
    x = abs(x);
    return x < 1 ? (1.5 * x - 2.5) * x * x + 1 : x < 2 ? ((-0.5 * x + 2.5) * x - 4) * x + 2 : 0;
}

// The cursor, drawn 1:1. dstSize holds its top-left corner here.
float4 ps_cursor(float4 pos : SV_Position) : SV_Target {
    return src.Load(int3(int2(floor(pos.xy)) - int2(dstSize), 0));
}

float4 ps_scale(float4 pos : SV_Position) : SV_Target {
    float2 step = srcSize / dstSize;
    float2 s = max(step, 1);              // widen the filter when shrinking, so nothing shimmers
    float2 c = pos.xy * step - 0.5;
    int2 lo = int2(ceil(c - 2 * s)), hi = int2(floor(c + 2 * s));
    float3 sum = 0;
    float total = 0;
    [loop] for (int y = lo.y; y <= hi.y; y++) {
        float wy = cubic((y - c.y) / s.y);
        [loop] for (int x = lo.x; x <= hi.x; x++) {
            float w = wy * cubic((x - c.x) / s.x);
            sum += w * px(int2(x, y));
            total += w;
        }
    }
    return float4(saturate(sum / total), 1);
}

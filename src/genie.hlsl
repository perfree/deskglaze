Texture2D t : register(t0); SamplerState s : register(s0);
cbuffer C : register(b0) { float2 size; float2 scale; float radius; float shade; float alpha; float soft; float2 trim; };
struct V { float4 p : SV_Position; float2 u : TEXCOORD0; };
V vs(float2 p : POSITION, float2 u : TEXCOORD0) { V o; o.p = float4(p, 0, 1); o.u = u; return o; }
float sd(float2 p, float r) { float2 q = abs(p - size * .5) - size * .5 + r; return length(max(q, 0)) + min(max(q.x, q.y), 0) - r; }
float4 ps(V i) : SV_Target {
  float2 p = i.u * size;
  float d = sd(p, radius);
  float e = max(length(fwidth(p)) * .7, .0001);
  float2 q = float2(saturate(i.u.x), clamp(i.u.y, (trim.x + .5) / size.y, 1 - (trim.y + .5) / size.y));
  if (scale.x < 1) q.x = min(q.x, 1 - .5 / size.x);
  float4 c = t.Sample(s, q * scale) * saturate(.5 - d / e);
  float o = max(sd(p - float2(0, soft * .25), radius), 0) / max(soft, 1);
  c.a += (1 - c.a) * shade * saturate(1 - o) * saturate(1 - o);
  return c * alpha;
}

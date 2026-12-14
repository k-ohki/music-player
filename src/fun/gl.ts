// WebGL2 の描画：レコード盤と小さなレベルメーター。どちらも全画面三角形 1 枚をシェーダーで塗るだけ

const VERT = `#version 300 es
out vec2 uv;
void main() {
  vec2 p = vec2((gl_VertexID << 1) & 2, gl_VertexID & 2);
  uv = p * 2.0 - 1.0;
  gl_Position = vec4(uv, 0.0, 1.0);
}`;

// 盤：テクスチャを回し、溝の陰影と光（回らない）を重ねる
const DISC = `#version 300 es
precision highp float;
in vec2 uv;
out vec4 o;
uniform sampler2D cover, disc;
uniform float ang, mode, hasCover, hasDisc;
const float R = 0.97, LABEL = 0.36;
vec2 tex(vec2 q, float r) { vec2 t = q * 0.5 / r + 0.5; return vec2(t.x, 1.0 - t.y); }
void main() {
  float r = length(uv), aa = fwidth(r);
  float mask = 1.0 - smoothstep(R - aa, R, r);
  if (mask <= 0.0) { o = vec4(0.0); return; }
  vec2 q = mat2(cos(ang), -sin(ang), sin(ang), cos(ang)) * uv;
  vec3 col;
  float grooves = smoothstep(0.37, 0.39, r) * (1.0 - smoothstep(0.93, 0.95, r));
  if (mode < 0.5) {
    // ピクチャーディスク：ジャケットを盤全体に
    col = hasCover > 0.5 ? texture(cover, tex(q, R)).rgb : vec3(0.13);
  } else {
    // 特別デザイン：盤面画像＋中央のラベルにジャケット。
    // 盤面画像がなければ、ジャケットの色を渦状にぼかして盤面を作る（盤と一緒に回る）
    if (hasDisc > 0.5) col = texture(disc, tex(q, R)).rgb;
    else if (hasCover > 0.5) {
      float a = atan(q.y, q.x) / 6.2831853;
      vec2 p = vec2(fract(a + r * 0.55), 0.15 + 0.7 * r);
      col = textureLod(cover, p, 2.5).rgb;
      col = clamp(mix(vec3(dot(col, vec3(0.3, 0.59, 0.11))), col, 1.5), 0.0, 1.0) * 0.9; // 色を少し鮮やかに
    } else col = vec3(0.13);
    if (r < LABEL && hasCover > 0.5) col = texture(cover, tex(q, LABEL)).rgb;
    col *= 1.0 - 0.5 * (smoothstep(LABEL - aa, LABEL, r) - smoothstep(LABEL + 0.008, LABEL + 0.008 + aa, r));
  }
  // 溝：細かい縞は画素より細くなると消す（モアレを出さない）
  float gf = 460.0, fade = clamp(1.5 - aa * gf, 0.0, 1.0);
  col *= 1.0 - 0.07 * grooves * fade * (0.5 + 0.5 * sin(r * gf));
  // 曲間の溝のような、少し太い輪をいくつか
  float rings = 0.0;
  for (int k = 0; k < 4; k++) rings += 1.0 - smoothstep(0.0, 0.004 + aa, abs(r - (0.5 + 0.11 * float(k))));
  col *= 1.0 - 0.18 * grooves * rings;
  // 固定の光：斜めの帯（盤が回っても動かないので、回転が分かる）
  float th = atan(uv.y, uv.x);
  col += grooves * 0.16 * pow(abs(cos(th - 0.75)), 28.0);
  col *= 0.86 + 0.14 * smoothstep(R, R - 0.06, r);
  col = mix(vec3(0.04), col, smoothstep(0.03, 0.03 + aa, r)); // 中心の穴
  o = vec4(col * mask, mask);
}`;

// レベルメーター：左右 2 本の LED。点灯は level、上端の点は peak
const SPEC = `#version 300 es
precision highp float;
in vec2 uv;
out vec4 o;
uniform float level[2], peak[2];
uniform vec3 lo, hi, off;
uniform vec2 px; // 1 セルの大きさ（ピクセル）
const float N = 2.0, S = 10.0;
void main() {
  vec2 p = uv * 0.5 + 0.5;
  vec2 c = vec2(p.x * N, p.y * S);
  vec2 f = fract(c);
  // セル間のすき間はピクセルで固定（大きさが変わっても揃う）
  if (f.x * px.x < 1.0 || f.x * px.x > px.x - 1.0 || f.y * px.y > px.y - 1.0) { o = vec4(0.0); return; }
  int i = int(c.x);
  float seg = floor(c.y);
  bool lit = seg < floor(level[i] * S + 0.5);
  bool top = peak[i] > 0.03 && seg == floor(peak[i] * S - 0.001);
  vec3 col = mix(lo, hi, seg / (S - 1.0));
  o = vec4(lit || top ? col : off, 1.0);
}`;

function program(gl: WebGL2RenderingContext, frag: string) {
  const p = gl.createProgram()!;
  for (const [type, src] of [[gl.VERTEX_SHADER, VERT], [gl.FRAGMENT_SHADER, frag]] as const) {
    const s = gl.createShader(type)!;
    gl.shaderSource(s, src);
    gl.compileShader(s);
    if (!gl.getShaderParameter(s, gl.COMPILE_STATUS)) throw new Error(gl.getShaderInfoLog(s) ?? "shader");
    gl.attachShader(p, s);
  }
  gl.linkProgram(p);
  if (!gl.getProgramParameter(p, gl.LINK_STATUS)) throw new Error(gl.getProgramInfoLog(p) ?? "link");
  return p;
}

export type Frame = {
  ang: number;
  mode: number; // 0: ピクチャーディスク 1: 特別デザイン
  level: Float32Array;
  peak: Float32Array;
  colors: { lo: number[]; hi: number[]; off: number[] };
};

export class Renderer {
  private gl: WebGL2RenderingContext;
  private disc: WebGLProgram;
  private spec: WebGLProgram;
  private tex: { cover: WebGLTexture; disc: WebGLTexture };
  private hasCover = false;
  private hasDisc = false;
  private u = new Map<string, WebGLUniformLocation | null>();

  constructor(private canvas: HTMLCanvasElement) {
    const gl = canvas.getContext("webgl2", { antialias: false, alpha: true, powerPreference: "low-power" });
    if (!gl) throw new Error("WebGL2 が使えません");
    this.gl = gl;
    this.disc = program(gl, DISC);
    this.spec = program(gl, SPEC);
    this.tex = { cover: gl.createTexture()!, disc: gl.createTexture()! };
    gl.useProgram(this.disc);
    gl.uniform1i(this.loc(this.disc, "cover"), 0);
    gl.uniform1i(this.loc(this.disc, "disc"), 1);
  }

  private loc(p: WebGLProgram, name: string) {
    const key = `${p === this.disc ? "d" : "s"}:${name}`;
    if (!this.u.has(key)) this.u.set(key, this.gl.getUniformLocation(p, name));
    return this.u.get(key)!;
  }

  /** 画像を GPU に送る（変わったときだけ呼ぶ） */
  setImage(which: "cover" | "disc", img: ImageBitmap | null) {
    const gl = this.gl;
    if (which === "cover") this.hasCover = !!img;
    else this.hasDisc = !!img;
    if (!img) return;
    gl.activeTexture(which === "cover" ? gl.TEXTURE0 : gl.TEXTURE1);
    gl.bindTexture(gl.TEXTURE_2D, this.tex[which]);
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, img);
    gl.generateMipmap(gl.TEXTURE_2D);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR_MIPMAP_LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.REPEAT); // 渦状の盤面で角度方向につなげる
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
  }

  /** 中央に正方形の盤、右端に小さなレベルメーター */
  draw(f: Frame) {
    const gl = this.gl, c = this.canvas;
    const dpr = Math.min(window.devicePixelRatio || 1, 2);
    const w = Math.round(c.clientWidth * dpr), h = Math.round(c.clientHeight * dpr);
    if (c.width !== w || c.height !== h) { c.width = w; c.height = h; }
    gl.clearColor(0, 0, 0, 0);
    gl.clear(gl.COLOR_BUFFER_BIT);

    const mw = Math.round(h * 0.05); // メーターの幅
    gl.viewport(Math.max(0, Math.round((w - mw - h) / 2)), 0, h, h);
    gl.useProgram(this.disc);
    gl.uniform1f(this.loc(this.disc, "ang"), f.ang);
    gl.uniform1f(this.loc(this.disc, "mode"), f.mode);
    gl.uniform1f(this.loc(this.disc, "hasCover"), this.hasCover ? 1 : 0);
    gl.uniform1f(this.loc(this.disc, "hasDisc"), this.hasDisc ? 1 : 0);
    gl.drawArrays(gl.TRIANGLES, 0, 3);

    const pad = Math.round(h * 0.3);
    gl.viewport(w - mw, pad, mw, h - pad * 2);
    gl.useProgram(this.spec);
    gl.uniform1fv(this.loc(this.spec, "level"), f.level);
    gl.uniform1fv(this.loc(this.spec, "peak"), f.peak);
    gl.uniform3fv(this.loc(this.spec, "lo"), f.colors.lo);
    gl.uniform3fv(this.loc(this.spec, "hi"), f.colors.hi);
    gl.uniform3fv(this.loc(this.spec, "off"), f.colors.off);
    gl.uniform2f(this.loc(this.spec, "px"), mw / 2, (h - pad * 2) / 10);
    gl.drawArrays(gl.TRIANGLES, 0, 3);
  }
}

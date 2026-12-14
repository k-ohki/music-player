// 再生エンジン（Rust 側）の窓口。曲の並びと「次の曲」は main.ts が決めて渡す
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

export type Item = { id: number; path: string; title: string; artist: string | null; album: string | null };

type Ev =
  | { kind: "track"; item: Item; dur: number; auto: boolean }
  | { kind: "pos"; id: number; pos: number; dur: number; playing: boolean }
  | { kind: "ended" }
  | { kind: "error"; id: number; msg: string }
  | { kind: "reset"; id: number; pos: number };

export type Handlers = {
  /** auto が true なら、前の曲から途切れずに移った */
  track(id: number, auto: boolean): void;
  time(): void;
  ended(): void;
  error(id: number, msg: string): void;
  /** 出力デバイスのレートが変わった：この位置から読み直す */
  reset(id: number, pos: number): void;
  /** OS のメディアキーなど */
  media(action: string): void;
};

const item = (t: Item): Item => ({ id: t.id, path: t.path, title: t.title, artist: t.artist, album: t.album });

export const player = {
  paused: true,
  pos: 0,
  dur: 0,
  /** 読み込み中の曲（イベントが届くまでの間に古い曲の位置を表示しないため） */
  loading: -1,

  load(t: Item, at = 0, play = true) {
    this.paused = !play;
    this.pos = at;
    this.loading = t.id;
    return invoke("player_load", { item: item(t), at, play });
  },
  setNext(t: Item | null) {
    return invoke("player_next", { item: t && item(t) });
  },
  seek(at: number) {
    this.pos = at;
    return invoke("player_seek", { at });
  },
  setPaused(p: boolean) {
    this.paused = p;
    return invoke("player_pause", { paused: p });
  },
  setVolume(v: number) {
    return invoke("player_volume", { v });
  },

  async listen(h: Handlers) {
    await listen<Ev>("player", ({ payload: e }) => {
      if (e.kind === "track") {
        this.loading = -1;
        this.dur = e.dur;
        h.track(e.item.id, e.auto);
      } else if (e.kind === "pos") {
        if (this.loading !== -1 && e.id !== this.loading) return;
        this.pos = e.pos;
        this.dur = e.dur || this.dur;
        h.time();
      } else if (e.kind === "ended") {
        this.paused = true;
        h.ended();
      } else if (e.kind === "error") h.error(e.id, e.msg);
      else if (e.kind === "reset") h.reset(e.id, e.pos);
    });
    await listen<string>("media", ({ payload }) => h.media(payload));
  },
};


/**
 * 貼り付ける文字列の後始末。
 *
 * シェルは「貼り付けの始まり・終わり」の印（ブラケットペースト）で囲まれた部分を、入力ではなく
 * 貼り付けとして扱い、改行があってもすぐには実行しない。貼り付ける文字列そのものに終わりの印が
 * 入っていると、そこで貼り付けが終わったことになり、残りがコマンドとして実行されてしまう。
 * 端末（xterm.js）は中身を確認しないので、渡す前に印を取り除く。
 */
// eslint-disable-next-line no-control-regex
const PASTE_MARKERS = /\u001b\[20[01]~/g;

export function sanitizePaste(text: string): string {
  let out = text;
  // 取り除いた結果、前後がつながって新しい印になることがあるので、なくなるまで繰り返す。
  for (;;) {
    const next = out.replace(PASTE_MARKERS, "");
    if (next === out) return out;
    out = next;
  }
}

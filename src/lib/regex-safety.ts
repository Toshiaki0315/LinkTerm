/**
 * 利用者が書いた正規表現を、画面のスレッドで安全に使うための道具。
 * 照合は途中で止められないので、時間がかかりすぎる形の式は、使う前に断る。
 */

export const escapeRegExp = (text: string) =>
  text.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");

/** `{n,}` `{n,m}`（繰り返しの回数に幅がある量指定子）の長さ。量指定子でなければ 0。 */
function rangeQuantifierLength(source: string, at: number): number {
  const m = /^\{\d+,\d*\}/.exec(source.slice(at));
  return m ? m[0].length : 0;
}

/** `{n}`（回数が決まっている量指定子）も含めた、`{…}` の長さ。 */
function braceQuantifierLength(source: string, at: number): number {
  const m = /^\{\d+(?:,\d*)?\}/.exec(source.slice(at));
  return m ? m[0].length : 0;
}

/**
 * 量指定子の入れ子（`(a+)+` `(a*)*` `(\w+\s?)+` など）があるか。
 *
 * この形は、一致しない文字列に対して照合の手数が爆発的に増え、画面全体が固まる。
 * 危険な式のすべてを見分けるものではない（`(a|aa)+` のような重なりのある選択は通る）ので、
 * 照合する文字列の長さの上限と合わせて使う。
 */
export function hasNestedQuantifier(source: string): boolean {
  // 開いているグループごとに「中に、回数に幅のある量指定子があるか」を持つ。
  const open: boolean[] = [];
  // 直前に閉じたグループが、中に量指定子を持っていたか（直後の量指定子の判定に使う）。
  let closedWithQuantifier = false;
  const markInner = () => {
    if (open.length > 0) open[open.length - 1] = true;
  };
  for (let i = 0; i < source.length; i++) {
    const c = source[i];
    const afterGroup = closedWithQuantifier;
    closedWithQuantifier = false;
    if (c === "\\") {
      i += 1;
    } else if (c === "[") {
      // 文字クラスの中の記号は、量指定子でもグループでもない。
      i += 1;
      if (source[i] === "^") i += 1;
      if (source[i] === "]") i += 1;
      while (i < source.length && source[i] !== "]") {
        if (source[i] === "\\") i += 1;
        i += 1;
      }
    } else if (c === "(") {
      open.push(false);
    } else if (c === ")") {
      const inner = open.pop() ?? false;
      closedWithQuantifier = inner;
      if (inner) markInner();
    } else if (c === "*" || c === "+") {
      if (afterGroup) return true;
      markInner();
    } else if (c === "{") {
      const any = braceQuantifierLength(source, i);
      if (any > 0) {
        if (afterGroup) return true;
        if (rangeQuantifierLength(source, i) > 0) markInner();
        i += any - 1;
      }
    }
  }
  return false;
}

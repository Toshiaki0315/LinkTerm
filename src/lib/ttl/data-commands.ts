import { TtlError } from "./errors";
import type { Value } from "./expr";
import { checkRegexSubject } from "./regex";
import {
  checksum,
  crc16,
  crc32,
  printf,
  rotate32,
  sprintf,
  strspecial,
} from "./strings";

/** 配列の要素数の上限。 */
const MAX_ARRAY_SIZE = 10_000;

/** 評価済みの引数。出力先（変数・配列の要素）は、名前と添字で持つ。 */
export type CommandValue = Value | { name: string; index?: number };

/** 命令の実装が使う、引数の取り出しと、変数の読み書き。 */
export interface CommandContext {
  /** 命令の名前（エラーメッセージ用）。 */
  name: string;
  v: CommandValue[];
  /** `i` 番目の引数（文字列・整数）。型が違えばエラー。 */
  str: (i: number) => string;
  num: (i: number) => number;
  /** `i` 番目の引数が指す出力先の鍵。 */
  target: (i: number) => string;
  store: (key: string, value: Value) => void;
  nameOf: (i: number) => string;
  setResult: (n: number) => void;
  /** `i` 番目の引数が指す変数の、いまの値（文字列）。型が違えばエラー。 */
  strVar: (i: number) => string;
  vars: Map<string, Value>;
  arrays: Map<string, { type: "int" | "str"; data: Value[] }>;
  /** 正規表現を作る。使えない式なら、エラー（`tryRegex` は `null`）。 */
  regex: (pattern: string) => RegExp;
  tryRegex: (pattern: string) => RegExp | null;
}

export function charOf(name: string, code: number): string {
  if (!(code >= 0 && code <= 0x10ffff))
    throw new TtlError(`${name}: 文字コードが範囲外です: ${code}`);
  return String.fromCodePoint(code);
}

/**
 * 文字列・数値・配列だけを扱う命令（端末・画面・接続に触れないもの）を実行する。
 * この中の命令でなければ、何もせず `false`。
 */
export function runDataCommand(ctx: CommandContext): boolean {
  const { name, v, str, num, target, store, nameOf, setResult, strVar } = ctx;
  switch (name) {
    case "strlen":
      setResult(str(0).length);
      return true;
    case "strcompare": {
      const a = str(0);
      const b = str(1);
      setResult(a < b ? -1 : a > b ? 1 : 0);
      return true;
    }
    case "strconcat":
      store(target(0), strVar(0) + str(1));
      return true;
    case "strcopy": {
      const s = str(0);
      const index = num(1);
      const len = num(2);
      if (index < 1 || len < 0)
        throw new TtlError("strcopy: 位置は 1 以上、長さは 0 以上が必要です");
      store(target(3), s.slice(index - 1, index - 1 + len));
      return true;
    }
    case "strinsert": {
      const cur = strVar(0);
      const index = num(1);
      if (index < 1) throw new TtlError("strinsert: 位置は 1 以上が必要です");
      const at = Math.min(index - 1, cur.length);
      store(target(0), cur.slice(0, at) + str(2) + cur.slice(at));
      return true;
    }
    case "strremove": {
      const cur = strVar(0);
      const index = num(1);
      const len = num(2);
      if (index < 1 || len < 0)
        throw new TtlError("strremove: 位置は 1 以上、長さは 0 以上が必要です");
      store(target(0), cur.slice(0, index - 1) + cur.slice(index - 1 + len));
      return true;
    }
    case "strreplace": {
      const cur = strVar(0);
      const index = num(1);
      if (index < 1) throw new TtlError("strreplace: 位置は 1 以上が必要です");
      const re = ctx.tryRegex(str(2));
      for (let i = 1; i <= 9; i++) ctx.vars.set(`groupmatchstr${i}`, "");
      if (!re) {
        setResult(-1);
        return true;
      }
      const head = cur.slice(0, index - 1);
      const tail = cur.slice(index - 1);
      const replacement = str(3);
      checkRegexSubject(name, tail);
      const m = re.exec(tail);
      if (!m) {
        setResult(0);
        return true;
      }
      const replaced = replacement.replace(/\\([0-9])/g, (_, d: string) =>
        d === "0" ? m[0] : (m[Number(d)] ?? ""),
      );
      store(
        target(0),
        head +
          tail.slice(0, m.index) +
          replaced +
          tail.slice(m.index + m[0].length),
      );
      ctx.vars.set("matchstr", m[0]);
      setResult(1);
      return true;
    }
    case "strscan":
      setResult(str(0).indexOf(str(1)) + 1);
      return true;
    case "strmatch": {
      const subject = str(0);
      checkRegexSubject(name, subject);
      const m = ctx.regex(str(1)).exec(subject);
      if (m) {
        ctx.vars.set("matchstr", m[0]);
        for (let i = 1; i <= 9; i++)
          ctx.vars.set(`groupmatchstr${i}`, m[i] ?? "");
      }
      setResult(m ? m.index + 1 : 0);
      return true;
    }
    case "strtrim": {
      const chars = str(1);
      let s = strVar(0);
      let a = 0;
      let b = s.length;
      while (a < b && chars.includes(s[a])) a += 1;
      while (b > a && chars.includes(s[b - 1])) b -= 1;
      s = s.slice(a, b);
      store(target(0), s);
      return true;
    }
    case "strspecial":
      store(target(0), strspecial(v.length > 1 ? str(1) : strVar(0)));
      return true;
    case "str2int": {
      const m = /^[-+]?(?:0x[0-9a-f]+|\$[0-9a-f]+|\d+)/i.exec(str(1).trim());
      if (m) {
        const text = m[0].replace(/^[-+]/, "");
        const sign = m[0].startsWith("-") ? -1 : 1;
        const magnitude = /^0x/i.test(text)
          ? parseInt(text.slice(2), 16)
          : text.startsWith("$")
            ? parseInt(text.slice(1), 16)
            : parseInt(text, 10);
        store(target(0), (sign * magnitude) | 0);
        setResult(1);
      } else {
        setResult(0);
      }
      return true;
    }
    case "int2str":
      store(target(0), String(num(1)));
      return true;
    case "tolower":
      store(target(0), str(1).toLowerCase());
      return true;
    case "toupper":
      store(target(0), str(1).toUpperCase());
      return true;
    case "code2str":
      store(target(0), charOf(name, num(1)));
      return true;
    case "str2code": {
      const s = str(1);
      store(target(0), s.length === 0 ? 0 : (s.codePointAt(0) as number));
      return true;
    }
    case "sprintf":
      ctx.vars.set("inputstr", sprintf(str(0), v.slice(1) as Value[], name));
      return true;
    case "sprintf2": {
      const r = printf(str(1), v.slice(2) as Value[]);
      if (r.code === 0) store(target(0), r.text);
      setResult(r.code);
      return true;
    }
    case "intdim":
    case "strdim": {
      const arrName = nameOf(0);
      const size = num(1);
      if (!(size >= 1 && size <= MAX_ARRAY_SIZE)) {
        throw new TtlError(
          `${name}: 要素数は 1〜${MAX_ARRAY_SIZE} にしてください`,
        );
      }
      if (ctx.arrays.has(arrName) || ctx.vars.has(arrName)) {
        throw new TtlError(`${name}: ${arrName} は、すでに使われています`);
      }
      const isInt = name === "intdim";
      ctx.arrays.set(arrName, {
        type: isInt ? "int" : "str",
        data: Array.from({ length: size }, () => (isInt ? 0 : "")),
      });
      return true;
    }
    case "strsplit": {
      const text = str(0);
      const delimiter = str(1);
      if (delimiter.length !== 1)
        throw new TtlError("strsplit: 区切りは1文字にしてください");
      const given = v.length > 2;
      const max = given ? num(2) : 9;
      if (max < 1 || max > 9)
        throw new TtlError("strsplit: 個数は 1〜9 にしてください");
      const parts = text.split(delimiter);
      let used: string[];
      if (given && parts.length > max) {
        used = [
          ...parts.slice(0, max - 1),
          parts.slice(max - 1).join(delimiter),
        ];
      } else {
        used = parts;
      }
      for (let i = 1; i <= 9; i++) {
        // 個数を指定しないで10個以上に分かれたときは、9番目だけに値を入れる。
        const piece = i < 9 || used.length <= 9 ? used[i - 1] : used[8];
        ctx.vars.set(`groupmatchstr${i}`, piece ?? "");
      }
      setResult(!given && parts.length > 9 ? 10 : used.length);
      return true;
    }
    case "strjoin": {
      const delimiter = str(1);
      const max = v.length > 2 ? num(2) : 9;
      if (max < 1 || max > 9)
        throw new TtlError("strjoin: 個数は 1〜9 にしてください");
      const pieces: string[] = [];
      for (let i = 1; i <= max; i++) {
        pieces.push(String(ctx.vars.get(`groupmatchstr${i}`) ?? ""));
      }
      // 後ろの空の groupmatchstr は、つなげない。
      while (pieces.length > 1 && pieces[pieces.length - 1] === "")
        pieces.pop();
      store(target(0), pieces.join(delimiter));
      return true;
    }
    case "checksum8":
    case "checksum16":
    case "checksum32":
      store(target(0), checksum(str(1), Number(name.slice(8)) as 8 | 16 | 32));
      return true;
    case "crc16":
      store(target(0), crc16(str(1)));
      return true;
    case "crc32":
      store(target(0), crc32(str(1)));
      return true;
    case "rotateleft":
    case "rotateright":
      store(target(0), rotate32(num(1), num(2), name === "rotateleft"));
      return true;
    default:
      return false;
  }
}

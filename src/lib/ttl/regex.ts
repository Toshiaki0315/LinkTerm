import { escapeRegExp, hasNestedQuantifier } from "../regex-safety";
import { TtlError } from "./errors";

/** 正規表現（`waitregex` / `strmatch` / `strreplace`）の長さの上限。 */
export const MAX_REGEX_CHARS = 500;
/**
 * 正規表現で照合する文字列の長さの上限。
 * 照合は画面と同じスレッドで動き、途中で止められないので、長い文字列は相手にしない。
 */
export const MAX_REGEX_SUBJECT_CHARS = 10_000;

export interface RegexOptions {
  ignoreCase: boolean;
  dotAll: boolean;
  /** パターンを正規表現ではなく、文字どおりに扱う。 */
  asis: boolean;
}

/** マクロの正規表現を作る。長すぎる・書式が正しくない・照合に時間がかかりすぎる形は例外。 */
export function compileRegex(pattern: string, options: RegexOptions): RegExp {
  if (pattern.length > MAX_REGEX_CHARS) {
    throw new TtlError(`正規表現が長すぎます（${MAX_REGEX_CHARS}文字まで）`);
  }
  const source = options.asis ? escapeRegExp(pattern) : pattern;
  if (hasNestedQuantifier(source)) {
    throw new TtlError(
      "この正規表現は使えません（(a+)+ のように、繰り返しの中の繰り返しは照合に時間がかかりすぎます）",
    );
  }
  const flags = `${options.ignoreCase ? "i" : ""}${options.dotAll ? "s" : ""}`;
  try {
    return new RegExp(source, flags);
  } catch (e) {
    throw new TtlError(
      `正規表現が正しくありません: ${e instanceof Error ? e.message : String(e)}`,
    );
  }
}

/** 照合する文字列が長すぎれば例外（`name` は命令の名前）。 */
export function checkRegexSubject(name: string, subject: string): void {
  if (subject.length > MAX_REGEX_SUBJECT_CHARS) {
    throw new TtlError(
      `${name}: 照合する文字列が長すぎます（${MAX_REGEX_SUBJECT_CHARS}文字まで）`,
    );
  }
}

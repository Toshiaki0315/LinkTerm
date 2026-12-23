import { describe, expect, it } from "vitest";
import { compileRegex } from "./regex";

const plain = { ignoreCase: false, dotAll: false, asis: false };

describe("compileRegex", () => {
  it("ASIS では、記号を文字どおりに扱う（入れ子の判定もしない）", () => {
    const re = compileRegex("(a+)+", { ...plain, asis: true });
    expect(re.test("x(a+)+y")).toBe(true);
  });

  it("オプションをフラグにする", () => {
    expect(compileRegex("a.b", { ...plain, ignoreCase: true }).flags).toBe("i");
    expect(compileRegex("a.b", { ...plain, dotAll: true }).flags).toBe("s");
  });

  it("長すぎる・書式が正しくない・危険な形は、理由つきの例外", () => {
    expect(() => compileRegex("a".repeat(501), plain)).toThrow("長すぎ");
    expect(() => compileRegex("(", plain)).toThrow("正しくありません");
    expect(() => compileRegex("(a+)+", plain)).toThrow("使えません");
  });
});

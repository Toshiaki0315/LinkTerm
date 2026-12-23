import { describe, expect, it } from "vitest";
import { hasNestedQuantifier } from "./regex-safety";

describe("hasNestedQuantifier", () => {
  it("繰り返しの中の繰り返しを見つける", () => {
    for (const s of [
      "^(a+)+$",
      "(a*)*",
      "(\\w+\\s?)+$",
      "(?:a{1,}){2,}b",
      "((a+)b)*",
      "(a+){3}",
      "(x[0-9]+y)+",
    ]) {
      expect(hasNestedQuantifier(s), s).toBe(true);
    }
  });

  it("入れ子でない量指定子、エスケープした記号、文字クラスの中の記号は対象にしない", () => {
    for (const s of [
      "id=([0-9]+)\\s+(ok|ng)",
      "(a\\+)+b",
      "([+*]+)",
      "(ab)+c*",
      "(a{3})+",
      "(a+)?b",
      "a{2,}b+",
      "[(]a+[)]+",
      "\\(a+\\)+",
      "(a|b)+",
      "x{",
    ]) {
      expect(hasNestedQuantifier(s), s).toBe(false);
    }
  });
});

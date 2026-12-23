import { describe, expect, it } from "vitest";
import { sanitizePaste } from "./paste";

describe("sanitizePaste", () => {
  it("ふつうの文字列（改行・タブ・日本語）は、そのまま", () => {
    expect(sanitizePaste("ls -la\n\techo 日本語\r\n")).toBe(
      "ls -la\n\techo 日本語\r\n",
    );
  });

  it("貼り付けの終わりの印を取り除く（残りが、貼り付けではなく入力として実行されないように）", () => {
    expect(sanitizePaste("safe\u001b[201~rm -rf ~\n")).toBe("saferm -rf ~\n");
    expect(sanitizePaste("a\u001b[200~b")).toBe("ab");
  });

  it("取り除いたあとに、印がつながって現れることもない", () => {
    const out = sanitizePaste(
      "x\u001b[20\u001b[201~1~y\u001b\u001b[201~[201~z",
    );
    expect(out).not.toContain("\u001b[201~");
    expect(out).not.toContain("\u001b[200~");
  });
});

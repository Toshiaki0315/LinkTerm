import { describe, expect, it } from "vitest";
import { errorMessage } from "./errors";

describe("errorMessage", () => {
  it("Error はメッセージ、それ以外（バックエンドが返す文字列など）は文字列にする", () => {
    expect(errorMessage(new Error("失敗"))).toBe("失敗");
    expect(errorMessage("接続できません")).toBe("接続できません");
    expect(errorMessage(42)).toBe("42");
    expect(errorMessage(undefined)).toBe("undefined");
  });
});

import { act, renderHook, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { usePersistedList } from "./usePersistedList";

describe("usePersistedList", () => {
  it("起動時に読み込み、保存するとバックエンドが返した内容に置き換える", async () => {
    const load = vi.fn().mockResolvedValue(["a"]);
    const save = vi.fn(async (next: string[]) => next.map((s) => s.trim()));
    const onError = vi.fn();
    const { result } = renderHook(() =>
      usePersistedList({ load, save, label: "スニペット", onError }),
    );
    expect(result.current[0]).toEqual([]);
    await waitFor(() => expect(result.current[0]).toEqual(["a"]));
    await act(() => result.current[1]([" b "]));
    expect(save).toHaveBeenCalledWith([" b "]);
    expect(result.current[0]).toEqual(["b"]);
    expect(onError).not.toHaveBeenCalled();
    expect(load).toHaveBeenCalledTimes(1);
  });

  it("読み込めなければ、理由つきで知らせる（一覧は空のまま）", async () => {
    const load = vi.fn().mockRejectedValue(new Error("壊れています"));
    const onError = vi.fn();
    const { result } = renderHook(() =>
      usePersistedList({ load, save: vi.fn(), label: "マクロ", onError }),
    );
    await waitFor(() =>
      expect(onError).toHaveBeenCalledWith(
        "マクロを読み込めません: 壊れています",
      ),
    );
    expect(result.current[0]).toEqual([]);
  });

  it("保存の失敗は呼び出し元へ伝え、一覧は変えない", async () => {
    const load = vi.fn().mockResolvedValue(["a"]);
    const save = vi.fn().mockRejectedValue(new Error("保存できません"));
    const { result } = renderHook(() =>
      usePersistedList({ load, save, label: "x", onError: vi.fn() }),
    );
    await waitFor(() => expect(result.current[0]).toEqual(["a"]));
    await expect(result.current[1](["b"])).rejects.toThrow("保存できません");
    expect(result.current[0]).toEqual(["a"]);
  });

  it("読み込みが終わる前に画面が消えたら、何もしない", async () => {
    let resolve!: (v: string[]) => void;
    const load = vi.fn(() => new Promise<string[]>((r) => (resolve = r)));
    const onError = vi.fn();
    const { unmount } = renderHook(() =>
      usePersistedList({ load, save: vi.fn(), label: "x", onError }),
    );
    unmount();
    await act(async () => resolve(["late"]));
    expect(onError).not.toHaveBeenCalled();
  });
});

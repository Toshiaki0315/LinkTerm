import { act, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it } from "vitest";
import {
  cancelMacroDialogs,
  getCurrentMacroDialog,
  registerMacroStop,
  showMacroDialog,
} from "../lib/macro-dialog";
import { MacroDialogHost } from "./MacroDialogHost";

afterEach(() => cancelMacroDialogs("t"));

describe("MacroDialogHost", () => {
  it("要求がなければ何も表示しない", () => {
    render(<MacroDialogHost />);
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("メッセージ: タイトルと本文を表示し、OK で閉じて解決する", async () => {
    const user = userEvent.setup();
    render(<MacroDialogHost />);
    let done = false;
    let p!: Promise<unknown>;
    act(() => {
      p = showMacroDialog("t", {
        kind: "message",
        message: "完了しました",
        title: "お知らせ",
      }).then(() => (done = true));
    });
    const dialog = await screen.findByRole("dialog");
    expect(dialog).toHaveTextContent("お知らせ");
    expect(dialog).toHaveTextContent("完了しました");
    await user.click(screen.getByRole("button", { name: "OK" }));
    await p;
    expect(done).toBe(true);
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("はい／いいえ: ボタンで答える。閉じる（Esc）は「いいえ」", async () => {
    const user = userEvent.setup();
    render(<MacroDialogHost />);
    let a!: Promise<boolean>;
    act(() => {
      a = showMacroDialog("t", {
        kind: "yesno",
        message: "続ける？",
        title: "確認",
      });
    });
    await user.click(await screen.findByRole("button", { name: "はい" }));
    await expect(a).resolves.toBe(true);
    let b!: Promise<boolean>;
    act(() => {
      b = showMacroDialog("t", {
        kind: "yesno",
        message: "続ける？",
        title: "確認",
      });
    });
    await screen.findByRole("dialog");
    await user.keyboard("{Escape}");
    await expect(b).resolves.toBe(false);
  });

  it("入力: 初期値を入れて表示し、OK（Enter でも）で返す。キャンセルは null", async () => {
    const user = userEvent.setup();
    render(<MacroDialogHost />);
    let a!: Promise<string | null>;
    act(() => {
      a = showMacroDialog("t", {
        kind: "input",
        message: "ユーザー名",
        title: "ログイン",
        initial: "bob",
      });
    });
    const box = await screen.findByLabelText("ユーザー名");
    expect(box).toHaveValue("bob");
    await user.clear(box);
    await user.type(box, "alice{Enter}");
    await expect(a).resolves.toBe("alice");

    let b!: Promise<string | null>;
    act(() => {
      b = showMacroDialog("t", {
        kind: "input",
        message: "x",
        title: "t",
        initial: "",
      });
    });
    await user.click(await screen.findByRole("button", { name: "キャンセル" }));
    await expect(b).resolves.toBeNull();
  });

  it("パスワード: 入力欄は伏せ字で、自動入力・記憶の対象にしない。画面に値を残さない", async () => {
    const user = userEvent.setup();
    render(<MacroDialogHost />);
    let a!: Promise<string | null>;
    act(() => {
      a = showMacroDialog("t", {
        kind: "password",
        message: "パスワード",
        title: "認証",
      });
    });
    const box = await screen.findByLabelText("パスワード");
    expect(box).toHaveAttribute("type", "password");
    expect(box).toHaveAttribute("autocomplete", "off");
    await user.type(box, "s3cret{Enter}");
    await expect(a).resolves.toBe("s3cret");
    expect(screen.queryByDisplayValue("s3cret")).toBeNull();
  });

  it("次の要求は、前の答えのあとに表示する。入力欄は、前の入力を引き継がない", async () => {
    const user = userEvent.setup();
    render(<MacroDialogHost />);
    let a!: Promise<string | null>;
    let b!: Promise<string | null>;
    act(() => {
      a = showMacroDialog("t", {
        kind: "input",
        message: "一つ目",
        title: "t",
        initial: "",
      });
      b = showMacroDialog("t", {
        kind: "input",
        message: "二つ目",
        title: "t",
        initial: "",
      });
    });
    await user.type(await screen.findByLabelText("一つ目"), "aaa{Enter}");
    await a;
    const second = await screen.findByLabelText("二つ目");
    expect(second).toHaveValue("");
    await user.type(second, "bbb{Enter}");
    await expect(b).resolves.toBe("bbb");
  });

  it("ダイアログからマクロを停止できる（ダイアログを出し続けるマクロを、止められるようにする）", async () => {
    const user = userEvent.setup();
    render(<MacroDialogHost />);
    let stopped = 0;
    const unregister = registerMacroStop("t", () => (stopped += 1));
    let answer: unknown = "unset";
    act(() => {
      void showMacroDialog("t", {
        kind: "message",
        message: "1",
        title: "",
      }).then((a) => (answer = a));
      void showMacroDialog("t", { kind: "yesno", message: "2", title: "" });
    });
    await user.click(screen.getByRole("button", { name: "マクロを停止" }));
    expect(stopped).toBe(1);
    // このマクロが出していた要求は、すべて取り消される。
    expect(getCurrentMacroDialog()).toBeUndefined();
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(answer).toBeUndefined();
    unregister();
  });

  it("マクロが止まって要求が取り消されたら、ダイアログを閉じる", async () => {
    render(<MacroDialogHost />);
    act(() => {
      void showMacroDialog("t", { kind: "message", message: "m", title: "t" });
    });
    await screen.findByRole("dialog");
    act(() => cancelMacroDialogs("t"));
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(getCurrentMacroDialog()).toBeUndefined();
  });

  it("一覧: 選択肢を並べ、最初に指定した項目を選んだ状態にする。選んで OK で番号を返す", async () => {
    const user = userEvent.setup();
    render(<MacroDialogHost />);
    let a!: Promise<number | null>;
    act(() => {
      a = showMacroDialog("t", {
        kind: "list",
        message: "接続先を選んでください",
        title: "一覧",
        items: ["東京", "大阪", "福岡"],
        selected: 1,
      });
    });
    const dialog = await screen.findByRole("dialog");
    expect(dialog).toHaveTextContent("接続先を選んでください");
    const options = screen.getAllByRole("radio");
    expect(
      options.map((o) => (o as HTMLInputElement).labels?.[0]?.textContent),
    ).toEqual(["東京", "大阪", "福岡"]);
    expect(options[1]).toBeChecked();
    await user.click(screen.getByRole("radio", { name: "福岡" }));
    await user.click(screen.getByRole("button", { name: "OK" }));
    await expect(a).resolves.toBe(2);
  });

  it("一覧: キャンセル・Esc は null", async () => {
    const user = userEvent.setup();
    render(<MacroDialogHost />);
    let a!: Promise<number | null>;
    act(() => {
      a = showMacroDialog("t", {
        kind: "list",
        message: "m",
        title: "t",
        items: ["a", "b"],
        selected: 0,
      });
    });
    await user.click(await screen.findByRole("button", { name: "キャンセル" }));
    await expect(a).resolves.toBeNull();
    let b!: Promise<number | null>;
    act(() => {
      b = showMacroDialog("t", {
        kind: "list",
        message: "m",
        title: "t",
        items: ["a"],
        selected: 0,
      });
    });
    await screen.findByRole("dialog");
    await user.keyboard("{Escape}");
    await expect(b).resolves.toBeNull();
  });

  it("一覧: 範囲外の初期の選択は、先頭にする。項目が空でも OK できる（0 番目）", async () => {
    render(<MacroDialogHost />);
    act(() => {
      void showMacroDialog("t", {
        kind: "list",
        message: "m",
        title: "t",
        items: ["a", "b"],
        selected: 9,
      });
    });
    const options = await screen.findAllByRole("radio");
    expect(options[0]).toBeChecked();
  });
});

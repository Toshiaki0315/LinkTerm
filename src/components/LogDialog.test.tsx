import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { LogDialog } from "./LogDialog";

function setup(
  onSubmit = vi.fn().mockResolvedValue(undefined),
  defaultPath = "/logs/alice.log",
) {
  const onOpenChange = vi.fn();
  const onPickPath = vi.fn().mockResolvedValue("/Users/me/chosen.log");
  const user = userEvent.setup();
  render(
    <LogDialog
      open
      onOpenChange={onOpenChange}
      defaultPath={defaultPath}
      onPickPath={onPickPath}
      onSubmit={onSubmit}
    />,
  );
  return { onSubmit, onOpenChange, onPickPath, user };
}

describe("LogDialog", () => {
  it("既定のパスと設定を表示する", () => {
    setup();
    expect(screen.getByLabelText("保存先")).toHaveValue("/logs/alice.log");
    expect(screen.getByLabelText("記録形式")).toHaveValue("Text");
    expect(
      screen.getByLabelText("行頭にタイムスタンプを付ける"),
    ).not.toBeChecked();
    expect(screen.getByLabelText("既存ファイルに追記する")).toBeChecked();
  });

  it("設定を渡して記録を開始し、ダイアログを閉じる", async () => {
    const { user, onSubmit, onOpenChange } = setup();
    await user.selectOptions(screen.getByLabelText("記録形式"), "Raw");
    await user.click(screen.getByLabelText("行頭にタイムスタンプを付ける"));
    await user.click(screen.getByRole("button", { name: "記録開始" }));
    await waitFor(() => expect(onSubmit).toHaveBeenCalled());
    expect(onSubmit).toHaveBeenCalledWith({
      path: "/logs/alice.log",
      mode: "Raw",
      timestamps: true,
      append: true,
    });
    await waitFor(() => expect(onOpenChange).toHaveBeenCalledWith(false));
  });

  it("保存先は手で書き換えられない。「変更…」で選んだ場所に替わる", async () => {
    const { user, onSubmit, onPickPath } = setup();
    const path = screen.getByLabelText("保存先");
    await user.type(path, "/etc/passwd");
    expect(path).toHaveValue("/logs/alice.log");
    await user.click(screen.getByRole("button", { name: "変更…" }));
    await waitFor(() => expect(path).toHaveValue("/Users/me/chosen.log"));
    // キャンセルしたら、そのまま。
    onPickPath.mockResolvedValueOnce(null);
    await user.click(screen.getByRole("button", { name: "変更…" }));
    await waitFor(() => expect(onPickPath).toHaveBeenCalledTimes(2));
    expect(path).toHaveValue("/Users/me/chosen.log");
    await user.click(screen.getByRole("button", { name: "記録開始" }));
    await waitFor(() => expect(onSubmit).toHaveBeenCalled());
    expect(onSubmit.mock.calls[0][0].path).toBe("/Users/me/chosen.log");
  });

  it("保存先を選べなければ、理由を表示する", async () => {
    const { user, onPickPath } = setup();
    onPickPath.mockRejectedValueOnce("ダイアログを開けません");
    await user.click(screen.getByRole("button", { name: "変更…" }));
    expect(
      await screen.findByText("保存先を選べません: ダイアログを開けません"),
    ).toBeInTheDocument();
  });

  it("保存先が決まっていなければ、エラーを表示して送信しない", async () => {
    const { user, onSubmit } = setup(undefined, "");
    await user.click(screen.getByRole("button", { name: "記録開始" }));
    expect(
      await screen.findByText("「変更…」から保存先を選んでください"),
    ).toBeInTheDocument();
    expect(onSubmit).not.toHaveBeenCalled();
  });

  it("開始に失敗したら理由を表示し、ダイアログは開いたままにする", async () => {
    const { user, onOpenChange } = setup(
      vi.fn().mockRejectedValue("権限がありません"),
    );
    await user.click(screen.getByRole("button", { name: "記録開始" }));
    expect(await screen.findByText(/権限がありません/)).toBeInTheDocument();
    expect(onOpenChange).not.toHaveBeenCalledWith(false);
  });
});

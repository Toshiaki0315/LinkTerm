import { useCallback, useEffect, useRef, useState } from "react";
import { errorMessage } from "../lib/errors";

interface Options<T> {
  /** 保存済みの一覧を読む。 */
  load: () => Promise<T[]>;
  /** 一覧を保存する。バックエンドが検証・整形した内容を返す。 */
  save: (next: T[]) => Promise<T[]>;
  /** 読み込みに失敗したときの知らせに使う名前（「スニペット」など）。 */
  label: string;
  onError: (message: string) => void;
}

/**
 * バックエンドに保存する一覧（スニペット・マクロなど）を、起動時に読み込んで持つ。
 * 返す `save` は、保存できたら一覧を置き換える。失敗は呼び出し元（ダイアログ）へ伝える。
 */
export function usePersistedList<T>({
  load,
  save,
  label,
  onError,
}: Options<T>): [T[], (next: T[]) => Promise<void>] {
  const [list, setList] = useState<T[]>([]);
  // 読み込みは起動時の1回だけ。渡される関数が描画のたびに変わっても、読み直さない。
  const first = useRef({ load, label, onError });

  useEffect(() => {
    let cancelled = false;
    const { load, label, onError } = first.current;
    load()
      .then((loaded) => {
        if (!cancelled) setList(loaded);
      })
      .catch((e: unknown) => {
        if (!cancelled) onError(`${label}を読み込めません: ${errorMessage(e)}`);
      });
    return () => {
      cancelled = true;
    };
  }, []);

  const saveRef = useRef(save);
  useEffect(() => {
    saveRef.current = save;
  });
  const saveList = useCallback(async (next: T[]) => {
    setList(await saveRef.current(next));
  }, []);

  return [list, saveList];
}

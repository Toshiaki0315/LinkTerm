/** 例外や拒否された Promise の値を、画面に出せる文字列にする。 */
export const errorMessage = (e: unknown): string =>
  e instanceof Error ? e.message : String(e);

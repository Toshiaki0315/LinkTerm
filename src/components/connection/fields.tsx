import type { FieldErrors } from "react-hook-form";
import type {
  ConnectionValues,
  ENCODINGS,
  TERM_TYPES,
} from "../../lib/connection-schema";
import { Label } from "../ui/label";

/** フォーム上は全項目を平坦に保持し、種別ごとの検証・切り出しは Zod が行う。 */
export interface FormValues {
  /** 保存済みの接続の選択・保存の指定。接続設定そのものではないため Zod の検証対象外。 */
  profileId: string;
  saveProfile: boolean;
  profileName: string;
  /** 保存するときのフォルダー。 */
  profileFolder: string;
  /** 保存するときのタグ（カンマ区切り）。 */
  profileTags: string;
  type: ConnectionValues["type"];
  encoding: (typeof ENCODINGS)[number];
  /** 端末の種類（TERM）。SSH / Telnet で使う。 */
  termType: (typeof TERM_TYPES)[number];
  /** タブの色。空は色なし。 */
  tabColor?: string;
  /** 接続後に実行するマクロの名前。空は実行しない。 */
  connectMacro: string;
  localEcho: "auto" | "on" | "off";
  host: string;
  port: number;
  username: string;
  useSshConfig: boolean;
  jumpHosts: string;
  forwards: string;
  socksPorts: string;
  remoteForwards: string;
  agentForwarding: boolean;
  authKind: "password" | "keychain" | "keyFile" | "agent";
  password: string;
  remember: boolean;
  keyPath: string;
  passphrase: string;
  /** 自動ログインのスクリプト（Telnet / シリアル）。 */
  loginScript: string;
  /** スクリプトの `{password}` に使う値。保存しない。 */
  loginPassword: string;
  txNewline: "Cr" | "Lf" | "CrLf";
  rxNewline: "Raw" | "LfToCrLf" | "CrToCrLf";
  serialPort: string;
  /** 一覧から選ばず、ポート名を手入力する。 */
  serialPortManual: boolean;
  baudRate: number;
  dataBits: "Five" | "Six" | "Seven" | "Eight";
  parity: "None" | "Odd" | "Even";
  stopBits: "One" | "Two";
  flowControl: "None" | "Software" | "Hardware";
}

/** 手入力を選ぶ選択肢の値。 */
export const MANUAL_PORT = "__manual__";

export const BAUD_RATES = [
  1200, 2400, 4800, 9600, 19200, 38400, 57600, 115200, 230400, 460800, 921600,
];

/** ラベルつきの入力欄。エラーがあれば、欄の下に出す。 */
export function Field({
  label,
  error,
  children,
}: {
  label: string;
  error?: string;
  children: (id: string) => React.ReactNode;
}) {
  const id = `field-${label}`;
  return (
    <div className="grid gap-1">
      <Label htmlFor={id}>{label}</Label>
      {children(id)}
      {error && (
        <p role="alert" className="text-xs text-red-400">
          {error}
        </p>
      )}
    </div>
  );
}

export const message = (
  errors: FieldErrors<FormValues>,
  key: keyof FormValues,
) => errors[key]?.message as string | undefined;

import type { FieldErrors, UseFormRegister } from "react-hook-form";
import { Button } from "../ui/button";
import { Input, Select } from "../ui/input";
import { Field, message, type FormValues } from "./fields";

interface Props {
  register: UseFormRegister<FormValues>;
  errors: FieldErrors<FormValues>;
  authKind: FormValues["authKind"];
  /** 入力中のホスト（Keychain のパスワードを削除する対象）。 */
  host: string;
  /** Keychain のパスワードを削除した結果の知らせ。入力中のホストが変わったら出さない。 */
  forgetNote: { host: string; text: string } | null;
  onForgetPassword: () => void;
}

/** 接続ダイアログの、SSH だけの入力欄（ユーザー名・踏み台・ポートフォワード・認証）。 */
export function ConnectionSshFields({
  register,
  errors,
  authKind,
  host,
  forgetNote,
  onForgetPassword: forgetPassword,
}: Props) {
  return (
    <>
      <Field label="ユーザー名" error={message(errors, "username")}>
        {(id) => (
          <Input
            id={id}
            autoComplete="off"
            placeholder="空欄なら ~/.ssh/config の User"
            {...register("username")}
          />
        )}
      </Field>
      <label className="flex items-center gap-2 text-sm">
        <input type="checkbox" {...register("useSshConfig")} />
        ~/.ssh/config を使う
      </label>
      <Field label="踏み台（ProxyJump）" error={message(errors, "jumpHosts")}>
        {(id) => (
          <Input
            id={id}
            autoComplete="off"
            placeholder="user@bastion:22,gateway（空欄なら ~/.ssh/config の設定）"
            {...register("jumpHosts")}
          />
        )}
      </Field>
      <Field label="ポートフォワード（-L）" error={message(errors, "forwards")}>
        {(id) => (
          <Input
            id={id}
            autoComplete="off"
            placeholder="8080:db.internal:5432,9000:localhost:80（この Mac の 127.0.0.1 のみ）"
            {...register("forwards")}
          />
        )}
      </Field>
      <Field
        label="リモートフォワード（-R）"
        error={message(errors, "remoteForwards")}
      >
        {(id) => (
          <Input
            id={id}
            autoComplete="off"
            placeholder="9000:localhost:3000（サーバーの localhost:9000 → この Mac の localhost:3000）。待ち受けアドレスは 0.0.0.0:9000:… のように先頭へ"
            {...register("remoteForwards")}
          />
        )}
      </Field>
      <label className="flex items-start gap-2 text-sm">
        <input
          type="checkbox"
          className="mt-1"
          {...register("agentForwarding")}
        />
        <span>
          SSH Agent を接続先へ転送する（-A）
          <span className="block text-xs text-amber-300">
            接続先の管理者や侵入者が、接続中はあなたの鍵で署名できてしまいます。信頼できる接続先だけで使ってください。
          </span>
        </span>
      </label>
      <Field
        label="SOCKS プロキシ（-D）のポート"
        error={message(errors, "socksPorts")}
      >
        {(id) => (
          <Input
            id={id}
            autoComplete="off"
            placeholder="1080（ブラウザのプロキシ設定に SOCKS5 127.0.0.1:1080）"
            {...register("socksPorts")}
          />
        )}
      </Field>
      <Field label="認証方式">
        {(id) => (
          <Select id={id} {...register("authKind")}>
            <option value="password">パスワード</option>
            <option value="keychain">Keychainの保存済みパスワード</option>
            <option value="keyFile">秘密鍵</option>
            <option value="agent">SSH Agent</option>
          </Select>
        )}
      </Field>
      {authKind === "password" && (
        <>
          <Field label="パスワード" error={message(errors, "password")}>
            {(id) => (
              <Input
                id={id}
                type="password"
                autoComplete="off"
                {...register("password")}
              />
            )}
          </Field>
          <label className="flex items-center gap-2 text-sm">
            <input type="checkbox" {...register("remember")} />
            Keychainに保存する
          </label>
        </>
      )}
      {authKind === "keychain" && (
        <div className="space-y-1">
          <Button
            type="button"
            variant="outline"
            disabled={!host?.trim()}
            onClick={forgetPassword}
          >
            保存済みパスワードを削除
          </Button>
          {forgetNote?.host === host && (
            <p role="status" className="text-xs text-muted-foreground">
              {forgetNote.text}
            </p>
          )}
        </div>
      )}
      {authKind === "keyFile" && (
        <>
          <Field label="秘密鍵のパス" error={message(errors, "keyPath")}>
            {(id) => (
              <Input
                id={id}
                placeholder="~/.ssh/id_ed25519（空欄なら ~/.ssh/config の IdentityFile）"
                {...register("keyPath")}
              />
            )}
          </Field>
          <Field label="パスフレーズ">
            {(id) => (
              <Input
                id={id}
                type="password"
                autoComplete="off"
                {...register("passphrase")}
              />
            )}
          </Field>
        </>
      )}
    </>
  );
}

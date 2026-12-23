import { useEffect, useState } from "react";
import { PLAIN_TEXT_PROPS } from "../lib/text-input";
import { Trash2 } from "lucide-react";
import { zodResolver } from "@hookform/resolvers/zod";
import { scriptUsesPassword } from "../lib/auto-login";
import { useForm, useWatch, type Resolver } from "react-hook-form";
import {
  connectionSchema,
  defaultConnectionValues,
  ENCODINGS,
  TERM_TYPES,
  stripSecrets,
  type ConnectionValues,
} from "../lib/connection-schema";
import { errorMessage } from "../lib/errors";
import {
  forgetSshPassword,
  listSerialPorts,
  listSshHosts,
  type ForgetPasswordTarget,
  type SavedProfile,
} from "../lib/terminal-api";
import {
  NO_FOLDER,
  folderNames,
  formatTags,
  groupProfiles,
  parseTagInput,
} from "../lib/profile-groups";
import { connectionKey, recentLabel, type RecentEntry } from "../lib/recent";
import { TAB_COLORS } from "../lib/tab-colors";
import { Button } from "./ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogTitle,
} from "./ui/dialog";
import type { Macro } from "../lib/macros";
import { ConnectionSerialFields } from "./connection/ConnectionSerialFields";
import { ConnectionSshFields } from "./connection/ConnectionSshFields";
import { Field, message, type FormValues } from "./connection/fields";
import { Input, Select } from "./ui/input";

interface Props {
  open: boolean;
  /** 開いたときの入力済みの値（再接続・保存済み接続の呼び出し用）。秘密情報は含めない。 */
  initialValues?: Partial<FormValues>;
  onOpenChange: (open: boolean) => void;
  onSubmit: (values: ConnectionValues, options?: SubmitOptions) => void;
  loadSerialPorts?: () => Promise<string[]>;
  /** ~/.ssh/config の Host の別名（ホスト名の候補）。 */
  loadSshHosts?: () => Promise<string[]>;
  /** Keychain に保存したパスワードを消す。消したアカウント名（`user@host:port`）を返す。 */
  onForgetPassword?: (target: ForgetPasswordTarget) => Promise<string>;
  profiles?: SavedProfile[];
  /** 保存しているマクロ（「接続後に実行するマクロ」の選択肢）。 */
  macros?: Macro[];
  /** 「管理…」（保存済みの接続の一覧・整理）。渡さなければボタンを出さない。 */
  onManageProfiles?: () => void;
  onDeleteProfile?: (id: string) => void;
  /** 最近使った接続先。選ぶと入力欄に反映する（パスワード類は含まない）。 */
  recents?: RecentEntry[];
}

/** 接続と同時に保存する場合の指定。`values` にパスワード類は含まれない。 */
export interface SubmitOptions {
  saveAs?: {
    id?: string;
    name: string;
    values: Record<string, unknown>;
    folder: string;
    tags: string[];
  };
}

const EXTRA_DEFAULTS = {
  profileId: "",
  saveProfile: false,
  profileName: "",
  profileFolder: "",
  profileTags: "",
  serialPortManual: false,
};

export function ConnectionDialog({
  open,
  initialValues,
  onOpenChange,
  onSubmit,
  loadSerialPorts = listSerialPorts,
  loadSshHosts = listSshHosts,
  onForgetPassword = forgetSshPassword,
  profiles = [],
  macros = [],
  onManageProfiles,
  onDeleteProfile,
  recents = [],
}: Props) {
  const {
    register,
    handleSubmit,
    control,
    setValue,
    getValues,
    reset,
    setError,
    formState: { errors },
  } = useForm<FormValues, unknown, ConnectionValues>({
    resolver: zodResolver(connectionSchema) as unknown as Resolver<
      FormValues,
      unknown,
      ConnectionValues
    >,
    defaultValues: { ...defaultConnectionValues, ...EXTRA_DEFAULTS },
  });
  const type = useWatch({ control, name: "type" });
  const authKind = useWatch({ control, name: "authKind" });
  const host = useWatch({ control, name: "host" });
  /** Keychain のパスワードを削除した結果の知らせ。入力中のホストが変わったら出さない。 */
  const [forgetNote, setForgetNote] = useState<{
    host: string;
    text: string;
  } | null>(null);
  const forgetPassword = () => {
    const { host, port, username, useSshConfig } = getValues();
    const note = (text: string) => setForgetNote({ host, text });
    onForgetPassword({ host: host.trim(), port, username, useSshConfig }).then(
      (account) => note(`${account} のパスワードを Keychain から削除しました`),
      (e: unknown) => note(`削除できません: ${errorMessage(e)}`),
    );
  };
  const loginScript = useWatch({ control, name: "loginScript" });
  const connectMacro = useWatch({ control, name: "connectMacro" }) ?? "";
  const [portList, setPortList] = useState<{
    ports: string[];
    error: string | null;
    loaded: boolean;
  }>({
    ports: [],
    error: null,
    loaded: false,
  });
  const { ports, error: portsError, loaded: portsLoaded } = portList;
  const [sshHosts, setSshHosts] = useState<string[]>([]);
  const serialPort = useWatch({ control, name: "serialPort" });
  const serialPortManual = useWatch({ control, name: "serialPortManual" });
  /** 手入力を選んだ場合、または（保存済みの接続などで）一覧にないポート名の場合。 */
  const manualPort =
    serialPortManual ||
    (portsLoaded && serialPort !== "" && !ports.includes(serialPort));

  useEffect(() => {
    // 閉じたら入力を破棄し（パスワード等の秘密情報をメモリに残さない）、開くたびに初期状態へ戻す。
    reset({
      ...defaultConnectionValues,
      ...EXTRA_DEFAULTS,
      ...(open ? initialValues : {}),
    });
  }, [open, initialValues, reset]);

  useEffect(() => {
    // 種別に応じた既定ポートへ切り替える（ユーザーが変更済みの値は維持する）。
    const port = getValues("port");
    if (type === "telnet" && port === 22) setValue("port", 23);
    if (type === "ssh" && port === 23) setValue("port", 22);
  }, [type, getValues, setValue]);

  useEffect(() => {
    if (!open || type !== "ssh") return;
    let cancelled = false;
    // 一覧が取れなくても入力は続けられる（候補が出ないだけ）。
    loadSshHosts()
      .then((hosts) => !cancelled && setSshHosts(hosts))
      .catch(() => !cancelled && setSshHosts([]));
    return () => {
      cancelled = true;
    };
  }, [open, type, loadSshHosts]);

  useEffect(() => {
    if (!open || type !== "serial") return;
    let cancelled = false;
    loadSerialPorts()
      .then(
        (ports) =>
          !cancelled && setPortList({ ports, error: null, loaded: true }),
      )
      .catch(
        (e: unknown) =>
          !cancelled &&
          setPortList({
            ports: [],
            error: `ポート一覧を取得できません: ${String(e)}`,
            loaded: true,
          }),
      );
    return () => {
      cancelled = true;
    };
  }, [open, type, loadSerialPorts]);

  const profileId = useWatch({ control, name: "profileId" });
  const saveProfile = useWatch({ control, name: "saveProfile" });
  const selectedProfile = profiles.find((p) => p.id === profileId);

  const loadProfile = (id: string) => {
    const profile = profiles.find((p) => p.id === id);
    reset({
      ...defaultConnectionValues,
      ...EXTRA_DEFAULTS,
      ...(profile?.values as Partial<FormValues> | undefined),
      profileId: profile ? id : "",
      profileFolder: profile?.folder ?? "",
      profileTags: formatTags(profile?.tags),
    });
  };

  const loadRecent = (index: number) => {
    const entry = recents[index];
    if (!entry) return;
    reset({
      ...defaultConnectionValues,
      ...EXTRA_DEFAULTS,
      ...(entry.values as Partial<FormValues>),
    });
  };

  const submit = handleSubmit((values) => {
    // ~/.ssh/config を使う場合、ユーザー名は設定ファイルの User で補える。別名でなければ入力が必要。
    if (
      values.type === "ssh" &&
      values.username === "" &&
      !sshHosts.includes(values.host.trim())
    ) {
      setError("username", { message: "ユーザー名を入力してください" });
      return;
    }
    const { profileId, saveProfile, profileName, profileFolder, profileTags } =
      getValues();
    let options: SubmitOptions | undefined;
    if (saveProfile) {
      const name = profileName.trim();
      if (name === "") {
        setError("profileName", { message: "保存名を入力してください" });
        return;
      }
      options = {
        saveAs: {
          id: profileId || undefined,
          name,
          values: stripSecrets(values),
          folder: profileFolder.trim(),
          tags: parseTagInput(profileTags),
        },
      };
    }
    onSubmit(values, options);
    onOpenChange(false);
  });

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent>
        <DialogTitle>新しい接続</DialogTitle>
        <DialogDescription className="sr-only">
          接続先の設定を入力してください
        </DialogDescription>
        <form onSubmit={submit} className="mt-4 grid gap-3" noValidate>
          {recents.length > 0 && (
            <Field label="最近使った接続">
              {(id) => (
                <Select
                  id={id}
                  value=""
                  onChange={(e) => loadRecent(Number(e.target.value))}
                >
                  <option value="" disabled hidden>
                    （選んで入力欄に反映）
                  </option>
                  {recents.map((r, i) => (
                    <option key={connectionKey(r.values)} value={i}>
                      {recentLabel(r.values)}
                    </option>
                  ))}
                </Select>
              )}
            </Field>
          )}

          {profiles.length > 0 && (
            <div className="grid grid-cols-[1fr_auto] items-end gap-2">
              <Field label="保存済みの接続">
                {(id) => (
                  <Select
                    id={id}
                    {...register("profileId", {
                      onChange: (e) => loadProfile(e.target.value),
                    })}
                  >
                    <option value="">（新規）</option>
                    {groupProfiles(profiles).map((g) =>
                      g.folder === NO_FOLDER ? (
                        g.profiles.map((p) => (
                          <option key={p.id} value={p.id}>
                            {p.name}
                          </option>
                        ))
                      ) : (
                        <optgroup key={g.folder} label={g.folder}>
                          {g.profiles.map((p) => (
                            <option key={p.id} value={p.id}>
                              {p.name}
                            </option>
                          ))}
                        </optgroup>
                      ),
                    )}
                  </Select>
                )}
              </Field>
              {onManageProfiles && !selectedProfile && (
                <Button
                  type="button"
                  variant="outline"
                  onClick={() => {
                    onOpenChange(false);
                    onManageProfiles();
                  }}
                >
                  管理…
                </Button>
              )}
              {selectedProfile && (
                <Button
                  type="button"
                  variant="outline"
                  aria-label="この保存済み接続を削除"
                  onClick={() => {
                    onDeleteProfile?.(selectedProfile.id);
                    setValue("profileId", "");
                  }}
                >
                  <Trash2 className="h-4 w-4" />
                </Button>
              )}
            </div>
          )}

          <Field label="接続種別">
            {(id) => (
              <Select id={id} {...register("type")}>
                <option value="local">ローカルシェル</option>
                <option value="ssh">SSH</option>
                <option value="telnet">Telnet</option>
                <option value="serial">シリアル</option>
              </Select>
            )}
          </Field>

          <Field label="エンコーディング">
            {(id) => (
              <Select id={id} {...register("encoding")}>
                {ENCODINGS.map((e) => (
                  <option key={e} value={e}>
                    {e}
                  </option>
                ))}
              </Select>
            )}
          </Field>

          {(type === "ssh" || type === "telnet") && (
            <Field label="端末の種類 (TERM)">
              {(id) => (
                <Select id={id} {...register("termType")}>
                  {TERM_TYPES.map((t) => (
                    <option key={t} value={t}>
                      {t}
                    </option>
                  ))}
                </Select>
              )}
            </Field>
          )}

          <Field label="接続後に実行するマクロ">
            {(id) => (
              <Select id={id} {...register("connectMacro")}>
                <option value="">なし</option>
                {macros.map((m) => (
                  <option key={m.id} value={m.name}>
                    {m.name}
                  </option>
                ))}
                {connectMacro !== "" &&
                  !macros.some((m) => m.name === connectMacro) && (
                    <option value={connectMacro}>
                      {connectMacro}（見つかりません）
                    </option>
                  )}
              </Select>
            )}
          </Field>

          <Field label="タブの色">
            {(id) => (
              <Select id={id} {...register("tabColor")}>
                <option value="">なし</option>
                {TAB_COLORS.map((c) => (
                  <option key={c.id} value={c.id}>
                    {c.label}
                  </option>
                ))}
              </Select>
            )}
          </Field>

          {type === "telnet" && (
            <p
              role="note"
              aria-label="Telnet の注意"
              className="rounded border border-amber-500/40 px-3 py-2 text-xs text-amber-300"
            >
              Telnet
              の通信は暗号化されません。ユーザー名・パスワード・入力した内容が、途中の経路で盗み見られたり、書き換えられたりするおそれがあります。信頼できるネットワークの中だけで使い、可能なら
              SSH を使ってください。
            </p>
          )}

          {(type === "ssh" || type === "telnet") && (
            <div className="grid grid-cols-[1fr_6rem] gap-2">
              <Field label="ホスト" error={message(errors, "host")}>
                {(id) => (
                  <>
                    <Input
                      id={id}
                      autoComplete="off"
                      list={type === "ssh" ? "ssh-host-suggestions" : undefined}
                      {...register("host")}
                    />
                    {type === "ssh" && (
                      <datalist id="ssh-host-suggestions">
                        {sshHosts.map((h) => (
                          <option key={h} value={h} />
                        ))}
                      </datalist>
                    )}
                  </>
                )}
              </Field>
              <Field label="ポート" error={message(errors, "port")}>
                {(id) => (
                  <Input
                    id={id}
                    type="number"
                    {...register("port", { valueAsNumber: true })}
                  />
                )}
              </Field>
            </div>
          )}

          {type === "ssh" && (
            <ConnectionSshFields
              register={register}
              errors={errors}
              authKind={authKind}
              host={host}
              forgetNote={forgetNote}
              onForgetPassword={forgetPassword}
            />
          )}

          {(type === "telnet" || type === "serial") && (
            <Field label="ローカルエコー">
              {(id) => (
                <Select id={id} {...register("localEcho")}>
                  <option value="auto">
                    自動（
                    {type === "telnet"
                      ? "サーバーがエコーしなければオン"
                      : "シリアルはオフ"}
                    ）
                  </option>
                  <option value="on">オン（入力を画面に表示する）</option>
                  <option value="off">オフ</option>
                </Select>
              )}
            </Field>
          )}

          {(type === "telnet" || type === "serial") && (
            <div className="grid grid-cols-2 gap-2">
              <Field label="送信改行">
                {(id) => (
                  <Select id={id} {...register("txNewline")}>
                    <option value="Cr">CR</option>
                    <option value="Lf">LF</option>
                    <option value="CrLf">CR+LF</option>
                  </Select>
                )}
              </Field>
              <Field label="受信改行">
                {(id) => (
                  <Select id={id} {...register("rxNewline")}>
                    <option value="Raw">変換しない</option>
                    <option value="LfToCrLf">LF → CR+LF</option>
                    <option value="CrToCrLf">CR → CR+LF</option>
                  </Select>
                )}
              </Field>
            </div>
          )}

          {(type === "telnet" || type === "serial") && (
            <>
              <Field
                label="自動ログイン（任意）"
                error={message(errors, "loginScript")}
              >
                {(id) => (
                  <textarea
                    id={id}
                    rows={3}
                    {...PLAIN_TEXT_PROPS}
                    placeholder={"login: => admin\nPassword: => {password}"}
                    className="w-full rounded-md border border-neutral-600 bg-neutral-900 px-3 py-2 font-mono text-sm placeholder:text-neutral-500 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-sky-500"
                    {...register("loginScript")}
                  />
                )}
              </Field>
              <p className="-mt-2 text-xs text-neutral-400">
                1行に「待つ文字列 =&gt; 送る文字列」。送ったあとに Enter
                を付けます。{"{password}"}
                は下のパスワードに置き換わります。
              </p>
              {scriptUsesPassword(loginScript ?? "") && (
                <Field
                  label="ログイン用パスワード"
                  error={message(errors, "loginPassword")}
                >
                  {(id) => (
                    <Input
                      id={id}
                      type="password"
                      autoComplete="off"
                      {...register("loginPassword")}
                    />
                  )}
                </Field>
              )}
            </>
          )}

          {type === "serial" && (
            <ConnectionSerialFields
              register={register}
              errors={errors}
              setValue={setValue}
              ports={ports}
              portsError={portsError}
              serialPort={serialPort}
              manualPort={manualPort}
            />
          )}

          <label className="flex items-center gap-2 text-sm">
            <input
              type="checkbox"
              {...register("saveProfile", {
                onChange: (e) => {
                  if (e.target.checked && !getValues("profileName")) {
                    setValue("profileName", selectedProfile?.name ?? "");
                  }
                },
              })}
            />
            この接続を保存する
          </label>
          {saveProfile && (
            <>
              <Field label="保存名" error={message(errors, "profileName")}>
                {(id) => (
                  <Input
                    id={id}
                    autoComplete="off"
                    {...register("profileName")}
                  />
                )}
              </Field>
              <div className="grid grid-cols-2 gap-2">
                <Field label="フォルダー（任意）">
                  {(id) => (
                    <Input
                      id={id}
                      autoComplete="off"
                      list="profile-folder-suggestions"
                      placeholder="例: 本番"
                      {...register("profileFolder")}
                    />
                  )}
                </Field>
                <Field label="タグ（任意・カンマ区切り）">
                  {(id) => (
                    <Input
                      id={id}
                      autoComplete="off"
                      placeholder="例: web, 東京"
                      {...register("profileTags")}
                    />
                  )}
                </Field>
              </div>
              <datalist id="profile-folder-suggestions">
                {folderNames(profiles).map((f) => (
                  <option key={f} value={f} />
                ))}
              </datalist>
            </>
          )}

          <div className="mt-2 flex justify-end gap-2">
            <Button
              type="button"
              variant="outline"
              onClick={() => onOpenChange(false)}
            >
              キャンセル
            </Button>
            <Button type="submit">接続</Button>
          </div>
        </form>
      </DialogContent>
    </Dialog>
  );
}

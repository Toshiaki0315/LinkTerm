import type {
  FieldErrors,
  UseFormRegister,
  UseFormSetValue,
} from "react-hook-form";
import { Input, Select } from "../ui/input";
import {
  BAUD_RATES,
  Field,
  MANUAL_PORT,
  message,
  type FormValues,
} from "./fields";

interface Props {
  register: UseFormRegister<FormValues>;
  errors: FieldErrors<FormValues>;
  setValue: UseFormSetValue<FormValues>;
  /** 見つかったシリアルポート。 */
  ports: string[];
  /** ポートの一覧を取れなかった理由。 */
  portsError: string | null;
  /** 選択中のポート名。 */
  serialPort: string;
  /** ポート名を手入力しているか（一覧にないポート名の場合も）。 */
  manualPort: boolean;
}

/** 接続ダイアログの、シリアルだけの入力欄（ポート・速度・データ形式・フロー制御）。 */
export function ConnectionSerialFields({
  register,
  errors,
  setValue,
  ports,
  portsError,
  serialPort,
  manualPort,
}: Props) {
  return (
    <>
      <Field label="シリアルポート" error={message(errors, "serialPort")}>
        {(id) => (
          <Select
            id={id}
            value={manualPort ? MANUAL_PORT : serialPort}
            onChange={(e) => {
              const manual = e.target.value === MANUAL_PORT;
              setValue("serialPortManual", manual);
              setValue("serialPort", manual ? "" : e.target.value, {
                shouldValidate: false,
              });
            }}
          >
            <option value="">選択してください</option>
            {ports.map((p) => (
              <option key={p} value={p}>
                {p}
              </option>
            ))}
            <option value={MANUAL_PORT}>手入力…</option>
          </Select>
        )}
      </Field>
      {manualPort && (
        <Field label="ポート名（手入力）">
          {(id) => (
            <Input
              id={id}
              autoComplete="off"
              placeholder="/dev/cu.usbserial-1410"
              {...register("serialPort")}
            />
          )}
        </Field>
      )}
      {portsError && (
        <p role="alert" className="text-xs text-red-400">
          {portsError}
        </p>
      )}
      <div className="grid grid-cols-2 gap-2">
        <Field label="ボーレート" error={message(errors, "baudRate")}>
          {(id) => (
            <Select id={id} {...register("baudRate", { valueAsNumber: true })}>
              {BAUD_RATES.map((b) => (
                <option key={b} value={b}>
                  {b}
                </option>
              ))}
            </Select>
          )}
        </Field>
        <Field label="データビット">
          {(id) => (
            <Select id={id} {...register("dataBits")}>
              <option value="Five">5</option>
              <option value="Six">6</option>
              <option value="Seven">7</option>
              <option value="Eight">8</option>
            </Select>
          )}
        </Field>
        <Field label="パリティ">
          {(id) => (
            <Select id={id} {...register("parity")}>
              <option value="None">なし</option>
              <option value="Odd">奇数</option>
              <option value="Even">偶数</option>
            </Select>
          )}
        </Field>
        <Field label="ストップビット">
          {(id) => (
            <Select id={id} {...register("stopBits")}>
              <option value="One">1</option>
              <option value="Two">2</option>
            </Select>
          )}
        </Field>
        <Field label="フロー制御">
          {(id) => (
            <Select id={id} {...register("flowControl")}>
              <option value="None">なし</option>
              <option value="Software">ソフトウェア (XON/XOFF)</option>
              <option value="Hardware">ハードウェア (RTS/CTS)</option>
            </Select>
          )}
        </Field>
      </div>
    </>
  );
}

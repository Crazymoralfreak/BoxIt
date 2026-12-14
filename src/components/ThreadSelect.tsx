import { useT } from "../i18n";

export function ThreadSelect({ limit, value, onChange }: {
  limit: number;
  value: number;
  onChange: (threads: number) => void;
}) {
  const { t } = useT();
  return (
    <label className="field">
      <span>{t("create.threads")}</span>
      <select value={value} onChange={(event) => onChange(Number(event.target.value))}>
        <option value={0}>{t("create.threadsAuto", { count: limit })}</option>
        {Array.from({ length: limit }, (_, index) => index + 1).map((count) => (
          <option key={count} value={count}>{count}</option>
        ))}
      </select>
    </label>
  );
}

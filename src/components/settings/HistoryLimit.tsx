import React, { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { commands } from "@/bindings";
import { useSettings } from "../../hooks/useSettings";
import { Button } from "../ui/Button";
import { Dialog } from "../ui/Dialog";
import { Input } from "../ui/Input";
import { SettingContainer } from "../ui/SettingContainer";

const MAX_HISTORY_LIMIT = 999999;

interface HistoryLimitProps {
  descriptionMode?: "tooltip" | "inline";
  grouped?: boolean;
}

export const HistoryLimit: React.FC<HistoryLimitProps> = ({
  descriptionMode = "inline",
  grouped = false,
}) => {
  const { t } = useTranslation();
  const { getSetting, updateSetting, isUpdating } = useSettings();

  const historyLimit = getSetting("history_limit") ?? 5;
  const [draft, setDraft] = useState(String(historyLimit));
  const [pending, setPending] = useState<{
    limit: number;
    count: number;
  } | null>(null);

  useEffect(() => setDraft(String(historyLimit)), [historyLimit]);

  // Saving a lower limit deletes entries at once, so the value is applied
  // only on blur or Enter, never per keystroke: typing "500" over "1000"
  // must not pass through "5". A reduction that deletes asks first.
  const commit = async () => {
    const value = parseInt(draft, 10);
    if (isNaN(value) || value < 0) {
      setDraft(String(historyLimit));
      return;
    }
    const limit = Math.min(value, MAX_HISTORY_LIMIT);
    setDraft(String(limit));
    if (limit === historyLimit) return;
    if (limit < historyLimit) {
      const result = await commands.countHistoryOverLimit(limit);
      const count = result.status === "ok" ? result.data : 0;
      if (count > 0) {
        setPending({ limit, count });
        return;
      }
    }
    updateSetting("history_limit", limit);
  };

  const cancel = () => {
    setPending(null);
    setDraft(String(historyLimit));
  };

  const confirm = () => {
    if (pending) updateSetting("history_limit", pending.limit);
    setPending(null);
  };

  return (
    <SettingContainer
      title={t("settings.debug.historyLimit.title")}
      description={t("settings.debug.historyLimit.description")}
      descriptionMode={descriptionMode}
      grouped={grouped}
      layout="horizontal"
    >
      <div className="flex items-center space-x-2">
        <Input
          type="number"
          min="0"
          max={MAX_HISTORY_LIMIT}
          value={draft}
          onChange={(event) => setDraft(event.target.value)}
          onBlur={commit}
          onKeyDown={(event) => {
            if (event.key === "Enter") event.currentTarget.blur();
            if (event.key === "Escape") setDraft(String(historyLimit));
          }}
          disabled={isUpdating("history_limit") || pending !== null}
          className="w-[6.5rem]"
        />
        <span className="text-sm text-text">
          {t("settings.debug.historyLimit.entries")}
        </span>
      </div>
      <Dialog
        open={pending !== null}
        title={t("settings.debug.historyLimit.confirmTitle")}
        closeLabel={t("common.close")}
        onOpenChange={(open) => {
          if (!open) cancel();
        }}
        footer={
          <div className="flex justify-end gap-2">
            <Button variant="secondary" onClick={cancel}>
              {t("settings.debug.historyLimit.keep")}
            </Button>
            <Button variant="danger" onClick={confirm}>
              {t("common.delete")}
            </Button>
          </div>
        }
      >
        <p className="text-sm">
          {t("settings.debug.historyLimit.confirmBody", {
            limit: pending?.limit ?? 0,
            count: pending?.count ?? 0,
          })}
        </p>
      </Dialog>
    </SettingContainer>
  );
};

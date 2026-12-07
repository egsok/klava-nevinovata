import React from "react";

interface SettingsGroupProps {
  title?: string;
  description?: string;
  children: React.ReactNode;
}

export const SettingsGroup: React.FC<SettingsGroupProps> = ({
  title,
  description,
  children,
}) => {
  return (
    <div className="space-y-2">
      {title && (
        <div className="px-4">
          <h2 className="font-mono text-[11px] font-medium text-ink-3 uppercase tracking-[0.14em]">
            {title}
          </h2>
          {description && (
            <p className="text-xs text-ink-3 mt-1">{description}</p>
          )}
        </div>
      )}
      <div className="bg-background border border-border-soft rounded-panel overflow-visible">
        <div className="divide-y divide-border-soft">{children}</div>
      </div>
    </div>
  );
};

import { useState } from "react";
import { GROUP_ANGLE_IDEAS, GROUP_ANGLE_MAX } from "../../../shared/personal-groups";
import { str, type RecordRow } from "../api";
import { defaultMemberAngle } from "../group-discuss";

export function MemberAngleField({
  bot,
  value,
  disabled,
  onChange,
  variant = "editor",
}: {
  bot: RecordRow;
  value: string;
  disabled?: boolean;
  onChange(value: string): void;
  variant?: "editor" | "hub";
}) {
  const [focused, setFocused] = useState(false);
  const name = str(bot.name);
  const fallback = defaultMemberAngle(bot);
  const showIdeas = focused && !value.trim() && !disabled;

  return (
    <div
      className={`group-angle-field is-${variant}`}
      onClick={(event) => event.stopPropagation()}
      onFocus={() => setFocused(true)}
      onBlur={(event) => {
        if (!event.currentTarget.contains(event.relatedTarget as Node | null)) setFocused(false);
      }}
    >
      <input
        type="text"
        className="group-angle-input"
        maxLength={GROUP_ANGLE_MAX}
        aria-label={`${name} 从哪个角度看`}
        placeholder={fallback || "从哪个角度看"}
        value={value}
        disabled={disabled}
        onChange={(event) => onChange(event.target.value)}
      />
      {showIdeas ? (
        <div className="group-angle-ideas" role="group" aria-label="常用角度">
          {GROUP_ANGLE_IDEAS.map((idea) => (
            <button
              key={idea}
              type="button"
              className="group-angle-idea"
              onMouseDown={(event) => event.preventDefault()}
              onClick={() => onChange(idea)}
            >
              {idea}
            </button>
          ))}
        </div>
      ) : null}
    </div>
  );
}

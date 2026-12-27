import { SegmentedControl } from "@radix-ui/themes";
import { MessageSquare, SquareTerminal } from "lucide-react";
import { viewTitle } from "../SplitView";
import { WhyOff } from "./WhyOff";

export type View = "chat" | "tui";

/** Chat or terminal view. Its header must be a `@container`: a narrow pane shows the icons only, so the name keeps its room. */
export function ViewSwitch({ shown, disabled, change }: {
  shown: View;
  /** Why there is no terminal view now. */
  disabled?: string;
  change: (to: View) => void;
}) {
  return (
    <WhyOff why={disabled}>
      <span title={disabled ?? viewTitle()} tabIndex={disabled ? 0 : undefined}
        onKeyDown={disabled ? (e) => { if (e.key === "Enter" || e.key === " ") { e.preventDefault(); e.currentTarget.click(); } } : undefined}>
        {/* While it is off the click goes to the span, which says why. */}
        <SegmentedControl.Root size="1" aria-label="View" className={disabled && "pointer-events-none"} value={shown} disabled={!!disabled} onValueChange={(to) => change(to as View)}>
          {([["chat", "Chat", MessageSquare], ["tui", "Terminal view", SquareTerminal]] as const).map(([value, label, Icon]) => (
            <SegmentedControl.Item key={value} value={value} aria-label={label}>
              <Icon size={14} className="@2xl:hidden" />
              <span className="@max-2xl:hidden">{label}</span>
            </SegmentedControl.Item>
          ))}
        </SegmentedControl.Root>
      </span>
    </WhyOff>
  );
}

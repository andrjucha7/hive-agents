import { Progress as Primitive } from "radix-ui";
import type { ComponentProps } from "react";
import { cn } from "@/lib/utils";

export function Progress({ className, value, max = 100, ...props }: ComponentProps<typeof Primitive.Root>) {
  const safeMax = Number.isFinite(max) && max > 0 ? max : 100;
  const pct = value != null && Number.isFinite(value) ? Math.min(100, Math.max(0, (value / safeMax) * 100)) : 0;
  return (
    <Primitive.Root
      data-slot="progress"
      value={value}
      max={max}
      className={cn("h-1.5 w-full overflow-hidden rounded-full bg-orbit-muted", className)}
      {...props}
    >
      <Primitive.Indicator
        data-slot="progress-indicator"
        className="h-full rounded-full bg-orbit-primary transition-[width]"
        style={{ width: `${pct}%` }}
      />
    </Primitive.Root>
  );
}

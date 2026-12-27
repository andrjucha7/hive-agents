import type { ComponentProps } from "react";
import { cn } from "@/lib/utils";

export function Input({ className, ...props }: ComponentProps<"input">) {
  return (
    <input
      data-slot="input"
      className={cn(
        "h-9 w-full min-w-0 rounded-md border border-orbit-input bg-transparent px-3 text-sm text-orbit-foreground outline-none transition-colors placeholder:text-orbit-muted-foreground",
        "focus-visible:ring-2 focus-visible:ring-orbit-ring aria-invalid:border-orbit-destructive disabled:cursor-not-allowed disabled:opacity-50",
        className,
      )}
      {...props}
    />
  );
}

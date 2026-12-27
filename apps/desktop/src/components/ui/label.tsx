import { Label as Primitive } from "radix-ui";
import type { ComponentProps } from "react";
import { cn } from "@/lib/utils";

export function Label({ className, ...props }: ComponentProps<typeof Primitive.Root>) {
  return (
    <Primitive.Root
      data-slot="label"
      className={cn("flex items-center gap-2 text-sm font-medium text-orbit-foreground select-none", className)}
      {...props}
    />
  );
}

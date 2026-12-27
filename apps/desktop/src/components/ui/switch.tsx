import { Switch as Primitive } from "radix-ui";
import type { ComponentProps } from "react";
import { cn } from "@/lib/utils";

export function Switch({ className, ...props }: ComponentProps<typeof Primitive.Root>) {
  return (
    <Primitive.Root
      data-slot="switch"
      className={cn(
        "inline-flex h-5 w-9 shrink-0 items-center rounded-full p-0.5 outline-none transition-colors data-[state=checked]:bg-orbit-primary data-[state=unchecked]:bg-orbit-input",
        "focus-visible:ring-2 focus-visible:ring-orbit-ring disabled:cursor-not-allowed disabled:opacity-50",
        className,
      )}
      {...props}
    >
      <Primitive.Thumb
        data-slot="switch-thumb"
        className="size-4 rounded-full transition-transform data-[state=checked]:translate-x-4 data-[state=checked]:bg-orbit-primary-foreground data-[state=unchecked]:bg-orbit-foreground"
      />
    </Primitive.Root>
  );
}

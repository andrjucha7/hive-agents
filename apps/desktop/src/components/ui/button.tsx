import { cva, type VariantProps } from "class-variance-authority";
import { Slot } from "radix-ui";
import type { ComponentProps } from "react";
import { cn } from "@/lib/utils";

export const buttonVariants = cva(
  "inline-flex shrink-0 items-center justify-center gap-2 rounded-md text-sm font-medium whitespace-nowrap outline-none transition-colors focus-visible:ring-2 focus-visible:ring-orbit-ring disabled:pointer-events-none disabled:opacity-50 [&_svg]:pointer-events-none [&_svg]:shrink-0 [&_svg:not([class*='size-'])]:size-4",
  {
    variants: {
      variant: {
        default: "bg-orbit-primary text-orbit-primary-foreground hover:bg-orbit-primary/90",
        secondary: "bg-orbit-secondary text-orbit-secondary-foreground hover:bg-orbit-secondary/80",
        outline: "border border-orbit-input bg-transparent text-orbit-foreground hover:bg-orbit-accent hover:text-orbit-accent-foreground",
        ghost: "bg-transparent text-orbit-foreground hover:bg-orbit-accent hover:text-orbit-accent-foreground",
        destructive: "bg-orbit-destructive/15 text-orbit-destructive hover:bg-orbit-destructive/25",
      },
      size: {
        default: "h-9 px-4",
        sm: "h-8 px-3 text-xs",
        icon: "size-9",
        "icon-sm": "size-7",
      },
    },
    defaultVariants: { variant: "default", size: "default" },
  },
);

type ButtonProps = ComponentProps<"button"> & VariantProps<typeof buttonVariants> & { asChild?: boolean };

export function Button({ className, variant, size, asChild = false, ...props }: ButtonProps) {
  const Comp = asChild ? Slot.Root : "button";
  return <Comp data-slot="button" className={cn(buttonVariants({ variant, size }), className)} {...props} />;
}

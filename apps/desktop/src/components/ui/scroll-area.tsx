import { ScrollArea as Primitive } from "radix-ui";
import { Children, isValidElement, type ComponentProps, type ReactElement } from "react";
import { cn } from "@/lib/utils";

function isScrollBar(child: unknown): child is ReactElement<ComponentProps<typeof ScrollBar>> {
  return isValidElement(child) && child.type === ScrollBar;
}

/** Scrolls vertically; for sideways scrolling, add `<ScrollBar orientation="horizontal" />` to the children. */
export function ScrollArea({ className, children, ...props }: ComponentProps<typeof Primitive.Root>) {
  const items = Children.toArray(children);
  const bars = items.filter(isScrollBar);
  const content = bars.length > 0 ? items.filter((child) => !isScrollBar(child)) : children;
  const hasVertical = bars.some((bar) => (bar.props.orientation ?? "vertical") === "vertical");
  return (
    <Primitive.Root data-slot="scroll-area" className={cn("relative overflow-hidden", className)} {...props}>
      <Primitive.Viewport
        data-slot="scroll-area-viewport"
        className="size-full rounded-[inherit] outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-orbit-ring"
      >
        {content}
      </Primitive.Viewport>
      {!hasVertical && <ScrollBar />}
      {bars}
      <Primitive.Corner />
    </Primitive.Root>
  );
}

export function ScrollBar({ className, orientation = "vertical", ...props }: ComponentProps<typeof Primitive.Scrollbar>) {
  return (
    <Primitive.Scrollbar
      data-slot="scroll-area-scrollbar"
      orientation={orientation}
      className={cn(
        "flex touch-none p-0.5 select-none data-[orientation=horizontal]:h-2 data-[orientation=horizontal]:flex-col data-[orientation=vertical]:w-2",
        className,
      )}
      {...props}
    >
      <Primitive.Thumb data-slot="scroll-area-thumb" className="relative flex-1 rounded-full bg-orbit-input" />
    </Primitive.Scrollbar>
  );
}

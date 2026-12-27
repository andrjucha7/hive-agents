import { Theme } from "@radix-ui/themes";
import type { ReactNode } from "react";

export function Providers({ children }: { children: ReactNode }) {
  return (
    <Theme appearance="dark" accentColor="amber" grayColor="sand" radius="medium" panelBackground="solid" hasBackground={false}>
      {children}
    </Theme>
  );
}

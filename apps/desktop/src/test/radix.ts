import { fireEvent, screen } from "@testing-library/react";

/** Opens a Radix or shadcn Select by its trigger and picks the option with this name. */
export async function pickOption(trigger: HTMLElement, name: string | RegExp) {
  fireEvent.keyDown(trigger, { key: "ArrowDown" });
  fireEvent.keyDown(await screen.findByRole("option", { name }), { key: "Enter" });
}

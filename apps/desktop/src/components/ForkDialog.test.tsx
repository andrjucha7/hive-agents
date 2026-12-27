// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { Providers } from "@/ui/Providers";
import { ForkDialog } from "./ForkDialog";

afterEach(cleanup);

const show = (fork: (mode: string) => Promise<void>, close = vi.fn()) => {
  render(<ForkDialog fork={fork} close={close} />, { wrapper: Providers });
  return close;
};
const forkButton = () => screen.getByRole("button", { name: "Fork" }) as HTMLButtonElement;

it("forks into the same folder unless a new worktree is picked", async () => {
  const fork = vi.fn(async () => {});
  const close = show(fork);
  expect(screen.getByRole("radio", { name: "Same folder" }).getAttribute("aria-checked")).toBe("true");
  fireEvent.click(forkButton());
  await waitFor(() => expect(close).toHaveBeenCalledTimes(1));
  fireEvent.click(screen.getByRole("radio", { name: "New worktree" }));
  fireEvent.click(forkButton());
  await waitFor(() => expect(close).toHaveBeenCalledTimes(2));
  expect(fork.mock.calls).toEqual([["shared"], ["worktree"]]);
});

it("shows a refusal inline, stays open and can try again", async () => {
  const fork = vi.fn().mockRejectedValueOnce(new Error("the workspace is not a git repository")).mockResolvedValue(undefined);
  const close = show(fork);
  fireEvent.click(screen.getByRole("radio", { name: "New worktree" }));
  fireEvent.click(forkButton());
  expect((await screen.findByRole("alert")).textContent).toBe("the workspace is not a git repository");
  expect(close).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole("radio", { name: "Same folder" }));
  expect(screen.queryByRole("alert")).toBeNull();
  fireEvent.click(forkButton());
  await waitFor(() => expect(close).toHaveBeenCalled());
});

it("forks once and stays open while the fork runs", () => {
  const fork = vi.fn(() => new Promise<void>(() => {}));
  const close = show(fork);
  const button = forkButton();
  act(() => {
    button.click();
    button.click();
  });
  expect(button.disabled).toBe(true);
  fireEvent.click(button);
  fireEvent.keyDown(screen.getByRole("dialog"), { key: "Escape" });
  expect(fork).toHaveBeenCalledTimes(1);
  expect(close).not.toHaveBeenCalled();
});

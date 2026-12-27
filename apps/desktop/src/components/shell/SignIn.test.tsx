// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { AccessBanner, ApproveBanner, NoticeBanner, SignInCard, SignInEndedBanner } from "./SignIn";

afterEach(cleanup);

const host = { id: "h1", label: "Box", url: "http://localhost:4317" };

function makeProps(over: Partial<Parameters<typeof SignInCard>[0]> = {}): Parameters<typeof SignInCard>[0] {
  return {
    host, auth: { authenticated: false, auth_required: true, rp_id: "box.example", origin: host.url, passkey_count: 1 },
    deviceCode: null, desktop: false, viaBrowser: vi.fn(), withPasskey: vi.fn(), registerPasskey: vi.fn(),
    ...over,
  };
}

it("shows a notice and dismisses it", () => {
  const dismiss = vi.fn();
  render(<NoticeBanner notice="Saved" dismiss={dismiss} />);
  expect(screen.getByText("Saved").closest(".rt-CalloutRoot")).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: "Dismiss" }));
  expect(dismiss).toHaveBeenCalledTimes(1);
});

it("names the machine whose sign-in ended, and signs in or dismisses it", () => {
  const props = { label: "Box", signIn: vi.fn(), dismiss: vi.fn() };
  render(<SignInEndedBanner {...props} />);
  expect(screen.getByText("Your sign-in to Box has ended.")).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: "Sign in" }));
  fireEvent.click(screen.getByRole("button", { name: "Dismiss" }));
  expect([props.signIn.mock.calls.length, props.dismiss.mock.calls.length]).toEqual([1, 1]);
});

it.each([[false, "Reload", /sign-in has ended.*Drafts and tabs are kept/], [true, "Open Settings", /^Box: .*service token/]])(
  "offers what helps when Cloudflare Access refuses (Mac app: %s)", (desktop, name, text) => {
    const props = { desktop, labels: ["Box"], reload: vi.fn(), openSecurity: vi.fn() };
    render(<AccessBanner {...props} />);
    expect(screen.getByText(text)).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name }));
    expect([props.reload.mock.calls.length, props.openSecurity.mock.calls.length]).toEqual(desktop ? [0, 1] : [1, 0]);
  });

it("shows the code to approve", () => {
  const approve = vi.fn();
  render(<ApproveBanner code="XYZ" approve={approve} />);
  expect(screen.getByText("XYZ").closest(".rt-CalloutRoot")).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: "Approve Desktop App" }));
  expect(approve).toHaveBeenCalledTimes(1);
});

describe("SignInCard", () => {
  it("says that a sign-in ended only when there was one", () => {
    const { rerender } = render(<SignInCard {...makeProps()} />);
    expect(screen.queryByText(/has ended/)).toBeNull();
    rerender(<SignInCard {...makeProps({ ended: true })} />);
    expect(screen.getByText("Your sign-in to Box has ended. Your drafts and tabs are kept.")).toBeTruthy();
  });
  it("offers a passkey, a new passkey and the browser on the web", () => {
    const props = makeProps();
    render(<SignInCard {...props} />);
    expect(screen.getByText("Sign in — Box").closest(".rt-Card")).toBeTruthy();
    expect(screen.getByText("box.example")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Sign in with Passkey" }));
    expect(props.withPasskey).toHaveBeenCalledTimes(1);
    fireEvent.click(screen.getByRole("button", { name: "Register New Passkey" }));
    expect(props.registerPasskey).toHaveBeenCalledTimes(1);
    fireEvent.click(screen.getByRole("button", { name: "Sign in via Browser (Touch ID)" }));
    expect(props.viaBrowser).toHaveBeenCalledTimes(1);
  });

  it("hides the passkey sign-in while the machine has none", () => {
    render(<SignInCard {...makeProps({ auth: null })} />);
    expect(screen.queryByText("Sign in with Passkey")).toBeNull();
    expect(screen.getByText("Register New Passkey")).toBeTruthy();
  });

  it("offers only the browser in the desktop app, and shows the code while it waits", () => {
    const props = makeProps({ desktop: true, deviceCode: { code: "ABC", verify_url: "http://v/ABC" } });
    render(<SignInCard {...props} />);
    expect(screen.getAllByRole("button")).toHaveLength(1);
    fireEvent.click(screen.getByRole("button", { name: "Sign in via Browser (Touch ID)" }));
    expect(props.viaBrowser).toHaveBeenCalledTimes(1);
    expect(screen.getByText("http://v/ABC")).toBeTruthy();
    expect(screen.getByText("ABC")).toBeTruthy();
  });
});

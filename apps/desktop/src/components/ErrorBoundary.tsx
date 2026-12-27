import { Component, type ReactNode } from "react";
import { Button, Card, Flex, Text } from "@radix-ui/themes";
import { crash } from "../useSessionData";

/** Shown in place of the app when it breaks while it draws: without it the window stays empty. */
export class ErrorBoundary extends Component<{ children: ReactNode; reload?: () => void }, { error?: string }> {
  state: { error?: string } = {};

  static getDerivedStateFromError(e: unknown) {
    return { error: e instanceof Error ? e.message : String(e) };
  }

  componentDidCatch() {
    crash.keepDrafts();
  }

  render() {
    if (this.state.error === undefined) return this.props.children;
    return (
      <Flex align="center" justify="center" p="5" height="100vh">
        <Card size="3" role="alert" className="w-full max-w-md">
          <Flex direction="column" gap="3" align="start">
            <Text size="3" weight="bold">Hive stopped because of an error</Text>
            <Text as="p" size="2">Your message drafts are kept. File edits that you did not save are lost.</Text>
            <Text as="p" size="1" color="gray" className="wrap-anywhere">{this.state.error}</Text>
            <Button onClick={this.props.reload ?? (() => window.location.reload())}>Reload</Button>
          </Flex>
        </Card>
      </Flex>
    );
  }
}

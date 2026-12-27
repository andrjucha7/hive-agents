import { Button, CheckboxGroup, Flex, RadioGroup, Text, TextArea } from "@radix-ui/themes";
import { useId, useState } from "react";
import { MessageCircleQuestion } from "lucide-react";
import type { Approval, ApprovalAnswer, QuestionPick } from "../api";
import { ApprovalCard, AskError, AskFrame, AskHeader, useSend, visible } from "./ApprovalCard";

interface Question {
  question: string;
  header?: string;
  multiSelect?: boolean;
  options?: { label: string; description?: string }[];
}
interface Reply {
  picks: string[];
  other: string;
}
interface CardProps {
  approval: Approval;
  answer: (a: ApprovalAnswer) => Promise<unknown>;
}

const EMPTY: Reply = { picks: [], other: "" };

/** The reply to `q` as hived takes it; undefined while there is none. Typed text goes as `other` (M6-R61). */
function replyOf(q: Question, { picks, other }: Reply): QuestionPick | QuestionPick[] | undefined {
  const text = other.trim();
  // In the order of the options, not of the clicks.
  const all: QuestionPick[] = (q.options ?? []).map((o) => o.label).filter((l) => picks.includes(l));
  if (text) all.push({ other: text });
  return q.multiSelect && all.length ? all : all[0];
}

/** The questions of claude's `AskUserQuestion`. `answer` rejects when the daemon did not take the answer. */
export function QuestionCard({ approval, answer }: CardProps) {
  const id = useId();
  /** By the index of the question: its text can be a name every object has, such as `constructor`. */
  const [replies, setReplies] = useState<Record<number, Reply>>({});
  const { busy, error, send } = useSend(answer);
  const asked = approval.input?.questions;
  const questions: Question[] = Array.isArray(asked) ? asked : [];
  const { status } = approval;

  if (status !== "pending")
    return (
      <AskFrame status={status} aria-label="Question">
        <AskHeader title={questions[0]?.question ?? "Question"}
          note={status === "allowed" ? "Answered" : status[0].toUpperCase() + status.slice(1)} />
      </AskFrame>
    );

  const answers = questions.map((q, i) => [q.question, replyOf(q, replies[i] ?? EMPTY)] as const);
  const ready = answers.length > 0 && answers.every(([, a]) => a !== undefined);

  return (
    <AskFrame status="pending" aria-label="Question">
      <AskHeader icon={<MessageCircleQuestion size={15} />} title="Question" />
      {questions.map((q, i) => {
        const reply = replies[i] ?? EMPTY;
        const set = (r: Reply) => setReplies((all) => ({ ...all, [i]: r }));
        const title = `${id}-${i}`;
        const field = q.options?.length ? "Other" : "Answer";
        const Group = q.multiSelect ? CheckboxGroup : RadioGroup;
        const options = q.options?.map((o) => (
          <Group.Item key={o.label} value={o.label}>
            {visible(o.label)}{o.description && <Text size="1" color="gray" ml="2">{visible(o.description)}</Text>}
          </Group.Item>
        ));
        return (
          <Flex key={i} direction="column" gap="2" my="1">
            <Text as="p" size="2" id={title}>
              {q.header && <Text size="1" color="gray" mr="2">{visible(q.header)}</Text>}
              {visible(q.question)}
            </Text>
            {options?.length ? q.multiSelect ? (
              <CheckboxGroup.Root size="1" color="amber" aria-labelledby={title} value={reply.picks}
                onValueChange={(picks) => set({ ...reply, picks })}>{options}</CheckboxGroup.Root>
            ) : (
              // null, not undefined: typed text clears the pick.
              <RadioGroup.Root size="1" color="amber" aria-labelledby={title} value={reply.picks[0] ?? null}
                onValueChange={(pick) => set({ picks: [pick], other: "" })}>{options}</RadioGroup.Root>
            ) : null}
            <Flex asChild direction="column" gap="1">
              <label>
                <Text size="1" color="gray">{field}</Text>
                <TextArea size="1" resize="vertical" aria-label={`${field}: ${q.question}`} value={reply.other}
                  onChange={(e) => set({ picks: q.multiSelect ? reply.picks : [], other: e.target.value })} />
              </label>
            </Flex>
          </Flex>
        );
      })}
      <Flex align="center" gap="2" wrap="wrap">
        <Button size="1" color="amber" disabled={busy || !ready} onClick={() => void send({
          decision: "answer", answers: Object.fromEntries(answers) as Record<string, QuestionPick | QuestionPick[]>,
        })}>Send</Button>
        <Button size="1" variant="soft" color="red" disabled={busy} onClick={() => void send({ decision: "deny" })}>Deny</Button>
      </Flex>
      <AskError error={error} />
    </AskFrame>
  );
}

/** The card of a tool call that waits: its questions for `AskUserQuestion`, else the approval. */
export function AskCard({ project, ...card }: CardProps & { project: string }) {
  return card.approval.tool === "AskUserQuestion" ? <QuestionCard {...card} /> : <ApprovalCard {...card} project={project} />;
}

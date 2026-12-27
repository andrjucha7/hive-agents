# Data-ownership and workflow map

This map answers two questions the decision record usually scatters: for each entity, which system holds the truth; and for each workflow that crosses systems, how it stays consistent when a step fails.

## Part 1: data ownership

1. **List the entities** that matter for correctness, money or compliance, from the schema plan, the API specs and the external systems (payment provider, telephony carrier, identity provider, queues, caches).
2. **Name the system of record** for each: the one place whose value wins in a disagreement. Note every copy (caches, replicas, vendor-side state) and how each is refreshed.
3. **Find the writers.** More than one writer is common or joint ownership. Propose a resolution: split the table, share a narrow data domain, delegate writes to the owner, or merge the parts. Put it to the user.
4. **Note retention and location** where the project has privacy or residency claims: where each entity is stored, for how long, and which claim it touches.

## Part 2: workflows (sagas)

1. **List every workflow that changes state in more than one system** without a single transaction. Examples: an order that charges a card and reserves stock; a call that books capacity, dials out and bills; a webhook delivery.
2. **Classify each by its dynamic coupling** and name its saga style:

   | Communication | Consistency | Coordination | Saga style | Typical trade-off |
   |---|---|---|---|---|
   | sync | atomic | orchestrated | Epic | Simplest to reason about; tightest coupling, lowest availability |
   | sync | atomic | choreographed | Phone Tag | No orchestrator, but error handling spreads across parts |
   | sync | eventual | orchestrated | Fairy Tale | Common sweet spot: one place runs the steps, each step commits on its own |
   | sync | eventual | choreographed | Time Travel | Good for simple pipelines; hard to see the overall state |
   | async | atomic | orchestrated | Fantasy Fiction | Atomicity over async is hard to get right; usually a smell |
   | async | atomic | choreographed | Horror Story | The hardest combination; avoid |
   | async | eventual | orchestrated | Parallel | Scales well; needs good monitoring of the orchestrator |
   | async | eventual | choreographed | Anthology | Most decoupled and scalable; hardest to debug and reason about |

   The names come from *Software Architecture: The Hard Parts*. Use them as shorthand, not as a target to reach.

3. **For each step, write the failure handling:** what happens when it fails, what compensates for the steps already done, how retries stay safe (idempotency key), and what reconciles an outcome that stays unclear (a periodic comparison against the other system, never an exactly-once assumption).
4. **Flag the risky ones:** atomic consistency over async messaging, steps with no compensation, external calls inside a database transaction, and reconciliation that nobody schedules.

## Template

```markdown
# Data ownership and workflows

## Entities

| Entity | System of record | Copies (and refresh) | Writers | Stored where, how long | Decision |
|---|---|---|---|---|---|
| <name> | <system> | <cache/vendor, how refreshed> | <parts> | <location, retention> | <ID> |

## Workflows

### <workflow name> — <saga style>

| Step | System | On failure | Compensation | Idempotent on | Reconciled by |
|---|---|---|---|---|---|
| 1 <action> | <system> | <behaviour> | <undo> | <key> | <job, schedule> |

**Risks:** <flags from step 4, or none>
```

---
name: architecture
description: Shared vocabulary and the three system-level artifacts for software architecture, the layer above code design: a ranked characteristics scorecard, a quantum map, and a data-ownership and workflow map. Use when the user wants to set up or rework a system's architecture, separate architecture from code design, rank what the system must be good at, decide what deploys or fails independently, work out who owns which data or how a cross-service workflow stays consistent, or when another skill needs the architecture vocabulary. For module and interface design inside one deployable, use `codebase-design`.
---

# Architecture

Architecture is the set of decisions that are expensive to change and span more than one deployable: what the system must be good at, which parts live and fail independently, and who owns which data. Code design (`codebase-design`) works inside one of those parts.

The vocabulary borrows from *Software Architecture: The Hard Parts* (Ford, Richards, Sadalage, Dehghani). Use the book as a source of ideas, not a method to follow: keep what helps the system in front of you and leave the rest. For a small system, lighter artifacts are usually the right answer.

## Glossary

Use these terms consistently; consistent language is what lets the artifacts, the decisions and the reviews refer to each other.

**Architecture characteristic**: a quality the system must have beyond its features, such as latency, availability, scalability, data residency, cost per unit or operability. It counts only if it is **ranked** and has a **target** a test or a dashboard can judge. _Avoid_: "non-functional requirement", "-ility" without a number.

**Architecture quantum**: an independently deployable part with high functional cohesion, whose pieces share static coupling and talk synchronously. Each quantum can have its own characteristics, availability target, deploy cadence and failure mode. A monolith is one quantum; a monolith plus a real-time worker that keeps running when the monolith is down is two.

**Static coupling**: what a part needs in order to start: shared databases, libraries, brokers, config, other services it can't boot without. It defines the quantum's edge.

**Dynamic coupling**: how parts talk at run time, along three dimensions: **communication** (synchronous or asynchronous), **consistency** (atomic or eventual) and **coordination** (orchestrated or choreographed).

**Granularity disintegrators / integrators**: forces that argue for splitting a part (different scope, volatility, scaling, fault tolerance, security, extensibility) versus keeping it together (shared transactions, tight workflow, shared code, data relationships). A split is justified only when the disintegrators win.

**Data ownership**: which part is the **system of record** for an entity and may write it. Single ownership is the default. Common ownership (many writers) and joint ownership (two writers) are smells, resolved by splitting the table, sharing a data domain, delegating writes to one owner, or merging the parts.

**Saga**: a workflow that changes state in more than one system without one transaction. It is named by its dynamic coupling (see [DATA-AND-WORKFLOWS.md](DATA-AND-WORKFLOWS.md)). Every saga needs a **compensation** for each failed step and a **reconciliation** for outcomes that stay unclear.

**Contract**: the agreed shape of what crosses a seam between quanta. **Strict** (schema-checked, versioned) or **loose** (name-value, tolerant reader). **Stamp coupling** is passing a large structure when the receiver needs a few fields.

**Fitness function**: an automated check that a characteristic or rule still holds. Build them with the `fitness-function` skill.

## The three artifacts

Each lives in the project's docs (check `AGENTS.md`/`CLAUDE.md` for where), is short enough to read in one sitting, and points to the decisions it rests on instead of copying them.

| Artifact | Answers | Build it with |
|---|---|---|
| **Characteristics scorecard** | What must this system be good at, in what order, and how good? | [CHARACTERISTICS.md](CHARACTERISTICS.md) |
| **Quantum map** | Which parts deploy and fail independently, and what does each need? | [QUANTA.md](QUANTA.md) |
| **Data-ownership and workflow map** | Who owns each entity, and how does each cross-system workflow stay consistent? | [DATA-AND-WORKFLOWS.md](DATA-AND-WORKFLOWS.md) |

Build them in that order: the quanta are judged against the characteristics, and the workflows run between the quanta. Read only the reference file for the artifact you are building.

## Working with the user

- **Facts are yours, rankings and targets are theirs.** Read the code, docs and decision record yourself. Put rankings, targets and boundary choices to the user with a recommendation, in `grilling` rounds when there are several.
- **Record decisions** under the project's decision IDs, the way the project already does it. Never record a choice the user hasn't made.
- **Use the other skills** for their parts: a rule that must stay true → `fitness-function`; a check of the finished artifacts → `design-review` at the architecture layer.

## Choices and unknowns

Two situations stall architecture work, and each has its own skill. Reach for it as soon as the situation comes up, without waiting to be asked:

- **A choice**: two or more workable options. Examples: a vendor, a pattern, a quantum boundary you could draw either way, a ranking that hinges on cost, or a blocker where no option is clearly right. Run `trade-off` before recommending anything. The record goes to the user, who decides.
- **An unknown**: a fact that only a measurement settles, such as latency, capacity, cost, or vendor or protocol behaviour the docs don't pin down. Run `spike` and do the free part of the measurement. Record the paid part as an open measurement, and mark every item that depends on it *proposed*.

A small choice that is easy to reverse and has one obvious answer needs no record. State it in one line and move on.

## Separating architecture from code design

When a project's design docs mix both layers, sort each decision by one test: **would changing it touch more than one quantum, a vendor, or where data lives?** If yes, it is architecture; if it only changes modules, interfaces or seams inside one quantum, it is code design. Architecture docs point down to the code-design docs, never the other way round.

The work is done when the requested artifacts exist, each item in them points to a decision or is marked *proposed*, and every proposed item has been put to the user.

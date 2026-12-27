# Quantum map

The quantum map names the parts that deploy and fail independently, so that availability, deploy, scaling and security choices are made per part instead of argued again for the whole system.

## Steps

1. **List the deployables.** Every binary, worker, managed service and datastore the system runs or depends on, from the infra and deploy docs or code.

2. **Trace static coupling.** For each deployable, list what it cannot start without: databases, brokers, caches, config stores, other services. Parts that share a must-have dependency at startup belong to the same quantum.

3. **Trace dynamic coupling.** For each pair of parts that talk, note communication (sync/async), consistency (atomic/eventual) and coordination (orchestrated/choreographed). A synchronous call that a request can't complete without pulls the two parts into one quantum *for that request*. Write down where a part is designed to keep working when the other is down. That is a real quantum edge.

4. **Draw the quanta.** Group the parts, name each quantum by what it does for the user, and draw it: boxes for quanta, the parts inside, labelled arrows for the cross-quantum links. A drawing beats a list here.

5. **Give each quantum its own profile.** Which ranked characteristics bind it, its availability target, how it deploys (cadence, drain time), how it scales, how it fails and what users notice, and its single points of failure.

6. **Check the granularity.** For each quantum, list the disintegrators and integrators in play (see the glossary). Flag a quantum the disintegrators argue to split, or two quanta the integrators argue to merge, as a *proposed* change with the forces written out. Splitting has real costs in coordination, consistency and operations; the default for a small team is fewer quanta.

## Template

```markdown
# Quantum map

<diagram>

| Quantum | Parts | Binding characteristics | Availability target | Deploy | Scales by | Fails how / user sees | Single points of failure |
|---|---|---|---|---|---|---|---|
| <name> | <deployables> | <ranks from scorecard> | <target> | <cadence, drain> | <axis> | <scenario> | <list> |

## Links between quanta

| From → to | What crosses | Communication | Consistency | Coordination | Contract | If the target is down |
|---|---|---|---|---|---|---|
| <A → B> | <calls/events> | sync/async | atomic/eventual | orchestrated/choreographed | strict/loose, spec | <behaviour> |

## Proposed granularity changes

<none, or: quantum, direction (split/merge), forces for and against, decision to ask for>
```

# Characteristics scorecard

The scorecard is the yardstick every architecture choice is weighed against. It is useful only if it is **short** (top three to five), **ranked** (when two conflict, the higher one wins) and **measurable** (each has a target).

## Steps

1. **Harvest candidates.** Read the decision record, the product pitch, legal and privacy claims, cost models and any incident or latency notes. List every quality the docs already defend, with the decision that defends it. Look for implicit ones too: a promise to customers ("data stays in country X"), an expensive operational constraint ("one person runs this"), a hard real-time path.

2. **Classify.** Mark each candidate as:
   - *operational* (latency, availability, scalability, elasticity, recoverability);
   - *structural* (maintainability, deployability, testability, operability by a small team);
   - *cross-cutting* (security, data residency, privacy, cost per unit, legal compliance).

   Drop anything that is really a feature, and anything every system needs with no special effort.

3. **Rank the top five.** Propose a ranking with a one-line reason each, and show the user one concrete conflict the ranking settles ("availability over cost: we pay for a hot standby"). The user decides the order.

4. **Set targets.** For each, a target a machine or a person can judge, the quantum it applies to, and how it will be checked:
   - a number with a unit and a percentile where it applies ("p95 time to first response ≤ 900 ms");
   - or a binary rule ("no personal data stored outside region X").

   Unknown targets become an open measurement (`spike`), not a guess.

5. **Note the rest.** List the candidates that didn't make the top five, so nobody re-adds them by accident.

## Template

```markdown
# Architecture characteristics

Ranked: when two conflict, the higher one wins. Decided: <decision ID>, <date>.

| Rank | Characteristic | Why it matters here | Target | Applies to (quantum) | Checked by |
|---|---|---|---|---|---|
| 1 | <name> | <one line> | <number + unit, or rule> | <quantum or all> | <fitness function, measurement ID, or judgement> |
| 2 | … | … | … | … | … |

**Conflicts this ranking settles:** <one or two examples>

**Considered, not ranked:** <names, one line each>
```

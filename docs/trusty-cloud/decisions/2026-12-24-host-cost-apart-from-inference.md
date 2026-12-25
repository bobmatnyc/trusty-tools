# Show host cost apart from inference cost

- **Date:** 2026-12-24
- **State:** requested by the owner; the mechanism is proposed
- **Follow-up:** [#14198](https://github.com/bobmatnyc/trusty-tools/issues/14198)

## Decision

Requested by the owner: host cost and inference cost are always shown apart, with an all-in total.

Proposed, not decided:

- Each figure is `measured`, `estimated` or `unknown`. An unknown amount is never 0.
- The total is a number only when both figures are known, and is `estimated` if either is. Otherwise it reads "at least $X; host unknown".
- The result file adds `model_basis`, `compute_basis` and `compute_items[]`. The `start` verb records an estimate for each figure, and `status` and the acceptance report show the same three lines.
- The signer log stays the source of inference cost.
- The 3.00 USD cap limits inference only, and the budget left is computed against inference.

Host cost by host:

| Host | Items | Mark |
|---|---|---|
| Linux build machine | No rental charge. Power and depreciation have no source. | Rental 0; local cost and host figure `unknown` |
| EC2 VM | Launch-to-terminate seconds, boot and idle included, at list rate, plus disk, address and transfer | `estimated` before the run. After it, metered use at list price, which is not the bill. |
| EKS | Cluster fee, node seconds including idle, disk, address, NAT | A share per session is always `estimated`. |

AWS list prices, us-east-1, read 2026-12-24. They are prices, not measured costs.

| Item | USD | Source |
|---|---|---|
| `m7i.large`, `m7i.2xlarge`, Linux | 0.1008, 0.4032 per hour | [EC2 price file](https://b0.p.awsstatic.com/pricing/2.0/meteredUnitMaps/ec2/USD/current/ec2-ondemand-without-sec-sel/US%20East%20(N.%20Virginia)/Linux/index.json) |
| gp3 storage | 0.08 per GB-month | [EBS price file](https://b0.p.awsstatic.com/pricing/2.0/meteredUnitMaps/ec2/USD/current/ebs.json) |
| Public IPv4 | 0.005 per hour | [VPC pricing](https://aws.amazon.com/vpc/pricing/) |
| EKS cluster | 0.10 per hour; 0.60 in extended support | [EKS pricing](https://aws.amazon.com/eks/pricing/) |
| NAT gateway, transfer out, EKS Auto Mode fee | unknown | No rate read |

## Reason

The cost of running a session on a host is a separate question from the cost of inference. The first live run's inference cost was 0.4775 USD, from the signer log. Its host cost is unknown.

| New part | Why nothing simpler works |
|---|---|
| A mark on each figure | A bare number does not say whether it was measured. |
| Basis and item fields | One compute number cannot say which items it covers or omits. |
| `unknown` for the build machine | The run tooling records 0.0 there, so a total reads as complete. |
| Estimate at `start` | No command records an estimate to compare the result with. |

The run tooling is on an unmerged branch ([#14167](https://github.com/bobmatnyc/trusty-tools/pull/14167)), so its result format can change before it merges. Related: [#14193](https://github.com/bobmatnyc/trusty-tools/issues/14193) (the result file does not take cost from the signer log).

## Alternatives

- Report one total. It hides which part is unknown.
- Count the build machine as 0. A total then reads as complete when it is not.

## Open questions

| Question | Proposed answer |
|---|---|
| Is "measured" metered use at list price, or only the AWS bill? | Metered use at list price, with that basis recorded. The bill is not read. |
| Should the build machine's local cost stay unknown, or is there a power and depreciation rate? | It stays unknown until a rate is given. |
| Does the budget cap cover inference only, or inference plus host? | Inference only. The signer sees only model calls, and the deadline bounds host time. |
| On EKS, how are the cluster fee and idle nodes divided between sessions? | They are not divided. They are shown as unallocated. |

## Replaces

The single `cost.known_usd` figure as the headline cost. Also the run tooling's rule that `budget_left_usd` is the budget minus the total cost (model plus compute); the proposal computes it against inference.

The split is not built or tested.

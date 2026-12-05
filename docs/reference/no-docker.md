# No Local Container Engine

Standing owner rule, ruling of 2026-11-14 (k8s, container work and builds run
on EVO): no Docker, container engine, VM or local k8s runs on this Mac.
[`CLAUDE.md`](../../CLAUDE.md) keeps the headline and points here.

- Never start Rancher Desktop, Docker, colima, lima, kind or minikube on this
  Mac, and never brief an agent to.
- A failing local `docker` is expected. Containers, image builds, compose and
  k8s run on the remote build host through `Skill(skill="instance-evo")`.
- A need for a local engine goes to the Architect. Do not start one to work
  around it.

# Product

<!-- impeccable:product-schema 1 -->

## Platform

web

## Users

AI engineers building LangChain / LangGraph applications. They keep Klepsydra open beside their editor, often for hours, to
inspect what an agent did on a run: which nodes ran, what each LLM call received and returned, how long it took, how many
tokens it used and what it cost. They also compare experiment runs on a dataset and manage the prompts their app pulls.
Admins (usually one of the same engineers) create projects, issue API keys and add teammates.

## Product Purpose

Self-hosted, multi-tenant LLM observability: every trace logged, grouped by session, with token and cost accounting, a
prompt registry that is the single source of truth, and datasets plus experiment runs to measure changes. Success: an
engineer finds why a run went wrong in seconds, and can prove a prompt change made things better before shipping it.

## Positioning

A fast, lightweight, open-source alternative to Langfuse and LangSmith: one small Rust binary, ClickHouse for traces,
Postgres for everything else, `docker compose up` to run it. Two lines (`import klepsydra; klepsydra.init()`) trace a whole
LangGraph app with no callbacks.

## Operating Context

- Desktop browser on a laptop or a large monitor, next to an IDE and a terminal.
- Data is dense and technical: nested span trees, JSON inputs and outputs, chat messages, token counts, USD costs,
  latencies, model names, session ids, UUIDs.
- Views: Traces, trace detail (span tree + span inspector), Sessions, Prompts (versions, labels such as `production`),
  Datasets and experiment runs (mean scores, cost, latency per run), Admin (projects, API keys, users), Sign-in.

## Capabilities and Constraints

- The UI is a single static `server/ui/index.html` embedded in the Rust binary: vanilla HTML, CSS and JS, no build step,
  no external requests (self-hosted, possibly air-gapped: no web fonts or CDNs).
- One sign-in method per deployment: password, Azure SSO (Microsoft Entra ID) or an emailed one-time code. With password
  (and SMTP) or code, people create their own account by an emailed code; it sees no project until an admin adds it.
- Users see only their projects; admins see all. New API keys are shown once.
- Open: product licence, public website.

## Brand Commitments

Name: Klepsydra (κλεψύδρα, the Athenian water clock that timed speeches in court). No company branding; Klepsydra has its own identity.
Logo: two separate cones of two-tone water that trade sides as they fall; files in `brand/`. Light mode uses a navy outline,
dark mode a light outline; never on a coloured background.

## Evidence on Hand

No logo, screenshots, customers, benchmarks for publication or testimonials exist yet. Measured on a laptop only:
~13,700 spans/s ingest on ClickHouse, ~19 ms session aggregation over 50,000 spans. Do not present these as benchmarks.

## Product Principles

1. Time to insight beats decoration: the cause of a bad run should be visible within two clicks.
2. Dense but legible: engineers read raw data all day; never hide fields they need, never make them squint.
3. Lightweight in every sense: one file, no dependencies, instant load, matching the Rust core.
4. Trustworthy numbers: costs, tokens and latencies are exact and consistently formatted.
5. Open-source first impression: the UI is the product's face for people evaluating it against Langfuse and LangSmith.

## Accessibility & Inclusion

No product-specific requirement established; meet WCAG 2.2 AA (contrast, keyboard navigation, visible focus).

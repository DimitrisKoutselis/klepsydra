<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="brand/klepsydra-wordmark-dark.svg">
    <img src="brand/klepsydra-wordmark-light.svg" alt="Klepsydra" width="340">
  </picture>
</p>

[![CI](https://github.com/DimitrisKoutselis/klepsydra/actions/workflows/ci.yml/badge.svg)](https://github.com/DimitrisKoutselis/klepsydra/actions/workflows/ci.yml)
[![PyPI](https://img.shields.io/pypi/v/klepsydra?cacheSeconds=3600)](https://pypi.org/project/klepsydra/)
[![npm](https://img.shields.io/npm/v/klepsydra?cacheSeconds=3600)](https://www.npmjs.com/package/klepsydra)
[![Docker Hub](https://img.shields.io/docker/v/dimitriskoytselis/klepsydra?label=docker&sort=semver&cacheSeconds=3600)](https://hub.docker.com/r/dimitriskoytselis/klepsydra)

Self-hosted, multi-tenant LLM observability: traces, sessions, token cost, prompt registry, datasets and experiments.
One Rust binary (~80 MB image, ~90 MB RAM). Traces go to ClickHouse; tenants, users, prompts and datasets to Postgres.

## Run it

The server is published on Docker Hub as [`dimitriskoytselis/klepsydra`](https://hub.docker.com/r/dimitriskoytselis/klepsydra)
(tags `latest`, `X.Y`, `X.Y.Z`; amd64 and arm64). It needs Postgres and ClickHouse, which the compose file starts. No clone needed:

```sh
curl -LO https://raw.githubusercontent.com/DimitrisKoutselis/klepsydra/main/docker-compose.yml
curl -L -o .env https://raw.githubusercontent.com/DimitrisKoutselis/klepsydra/main/.env.example
# edit .env: set the passwords and KLEPSYDRA_ADMIN_EMAIL / KLEPSYDRA_ADMIN_PASSWORD
docker compose up -d          # UI and API on http://localhost:3000
```

Pin a version with `KLEPSYDRA_IMAGE=dimitriskoytselis/klepsydra:0.5.2` in `.env`. From a clone of this repository,
`docker compose up -d --build` builds the checkout instead of pulling.

Sign in as the admin, open **Admin**, create a project (one tenant) and copy its API key: it is shown once and
only its hash is stored. The server creates `KLEPSYDRA_ADMIN_EMAIL` on its first start only. Restarts and upgrades
leave it alone, so once other admins exist you can delete or demote that account. Should every admin be lost,
`KLEPSYDRA_ADMIN_TOKEN` can still create one: `POST /admin/users` with `"is_admin": true`. Add users there and tick the projects each may see; admins see every project.

## Sign-in

`KLEPSYDRA_AUTH_METHOD` in `docker-compose.yml` (or `.env`) picks the one sign-in method of the deployment:
`password`, `azure` or `otp`. The login page shows only that method. A misconfigured method stops the server at
startup with the missing variable named.

People can create their own account with `password` (when SMTP is set) and with `otp`: an emailed code proves they
own the address. **A new account sees no project until an admin adds it to one** under Admin, so signing up grants
nothing by itself. With `azure`, an admin adds each user.

| Method | Settings | Notes |
|---|---|---|
| `password` | none; SMTP optional | argon2id hashes; 10 failures per email lock it for 15 minutes. With SMTP set, "Create one or reset it" on the login page emails a code, then sets the password: that is both sign-up and password reset. Without SMTP, admins add users and set passwords. |
| `azure` | `AZURE_TENANT_ID`, `AZURE_CLIENT_ID`, `AZURE_CLIENT_SECRET`, `KLEPSYDRA_PUBLIC_URL` | Microsoft Entra ID, OIDC code flow with PKCE. The user's email (or UPN) must match a Klepsydra user. |
| `otp` | `SMTP_HOST`, `SMTP_PORT`, `SMTP_TLS`, `SMTP_USERNAME`, `SMTP_PASSWORD`, `SMTP_FROM` | 6-digit code by email, valid 10 minutes, 5 attempts, at most one per minute. The first code creates the account. |

Azure setup: in Entra ID, **App registrations → New registration**, single tenant. Add a **Web** redirect URI
`<KLEPSYDRA_PUBLIC_URL>/auth/azure/callback`, create a client secret, and copy the Directory (tenant) ID,
Application (client) ID and secret value into the three variables. `AZURE_TENANT_ID` must be the GUID: a
multi-tenant authority (`common`, `organizations`) would let any tenant claim any email, so it is refused.
Other clouds: set `AZURE_AUTHORITY` (e.g. `https://login.microsoftonline.us`).

Serve Klepsydra over HTTPS in production and set `KLEPSYDRA_PUBLIC_URL` to the https address: cookies are then
marked `Secure`. Scripts can still call `/admin/*` with `Authorization: Bearer $KLEPSYDRA_ADMIN_TOKEN`:

```sh
curl -X POST localhost:3000/admin/projects -H "Authorization: Bearer $KLEPSYDRA_ADMIN_TOKEN" \
     -H "Content-Type: application/json" -d '{"name": "my-app"}'
# {"project_id": "...", "name": "my-app", "api_key": "ak_..."}
```

## Use it from LangChain / LangGraph

```sh
pip install "klepsydra[langchain]"   # from PyPI; leave out [langchain] for the dependency-free core
export KLEPSYDRA_HOST=http://localhost:3000 KLEPSYDRA_API_KEY=ak_...
```

```python
import klepsydra
klepsydra.init()   # from here on every LangChain / LangGraph run is traced: no callbacks to pass

graph.invoke(state, config={"configurable": {"thread_id": "chat-42"}})   # thread_id becomes the session

@klepsydra.observe                       # trace your own functions; LangChain runs inside nest under them
def handle(question): ...

with klepsydra.session("chat-42", user_id="u1"):   # or set the session explicitly
    handle("hi")
```

Tokens come from the provider's usage report on each LLM response. Cost = tokens × the price of the
longest matching model prefix (`gpt-6-luna-2026-09-22` matches `gpt-6-luna`). Standard-tier prices for about 80
common OpenAI, Anthropic, Google, xAI, Mistral and DeepSeek models ship with each release (see `server/migrations`,
sourced from LiteLLM's price list). Input tokens read from a prompt cache (`cached_input_tokens`, which the SDK reads
from the usage report) are charged at the model's cached rate. Default cached rates are set for the OpenAI, Anthropic,
xAI and DeepSeek models. A model with no cached rate charges cached tokens at the input rate. Batch and long-context
discounts, and Anthropic's cache writes, are not modelled. A deployment
name that starts with the model name (`gpt-6-luna-myazure`) is priced as that model; set your own price for any other
name, or to override a default, per project:

```sh
curl -X POST localhost:3000/v1/models -H "Authorization: Bearer ak_..." -H "Content-Type: application/json" \
     -d '{"model": "my-azure-gpt4o", "input_per_mtok": 2.5, "cached_input_per_mtok": 1.25, "output_per_mtok": 10}'
curl -X POST localhost:3000/v1/models/recompute -H "Authorization: Bearer ak_..."   # reprice stored spans
```

A new price applies to spans ingested from then on. **Recompute stored costs** (Admin, a project's settings) or
`POST /v1/models/recompute` reprices the spans already stored. It leaves alone the costs your app sent itself.

### Trace OpenAI or Anthropic calls without LangChain

```python
from openai import OpenAI
client = klepsydra.wrap(OpenAI())      # or klepsydra.wrap(Anthropic()), the async clients, AzureOpenAI, ...
client.chat.completions.create(model="gpt-4o-mini", messages=[...])   # a generation span: model, tokens, cost
```

Calls nest under the span open at the time (`@observe`, `span()`), streamed calls included. From Node.js, the
dependency-free SDK (`npm install klepsydra`, source in `sdk/typescript`) does the same:

```js
import * as klepsydra from 'klepsydra';
klepsydra.init();                                   // KLEPSYDRA_HOST, KLEPSYDRA_API_KEY
const openai = klepsydra.wrap(new OpenAI());
await klepsydra.span('answer', async (s) => { s.output = await work(); return s.output; });
```

### Scores and feedback

Attach scores to traces: a user's thumbs up, a reviewer's grade, your own checks.

```python
@klepsydra.observe
def handle(question):
    tid = klepsydra.current_trace_id()    # keep it, e.g. send it to the front end with the answer
    ...

klepsydra.score("thumbs_up", True, trace_id=tid, comment="exactly what I needed")   # or POST /v1/scores
```

A value is a number, or true / false (1 / 0). Pass the `id` of an earlier score to replace it, for example when a user
changes their vote. Reviewers add scores on the trace page. The Traces list shows each trace's mean score per name, and
Dashboards can chart scores (source **Scores**).

### Online evaluation

The LLM judge can grade live traffic, not only experiments. In **Admin**, open a project's **Settings and keys** and
set the share of finished traces to judge, and optionally the criteria and the model. Each sampled trace gets an
`llm_judge` score from 0 to 1, with the judge's reason as the comment. Sampling is by trace id, so a trace is judged at
most once. This needs a model on the server (see `LLM_PROVIDER` below).

### OpenTelemetry traces

Any app with an OpenTelemetry exporter can send traces, in any language: point the OTLP/HTTP exporter at Klepsydra.

```sh
OTEL_EXPORTER_OTLP_TRACES_ENDPOINT=http://localhost:3000/v1/traces
OTEL_EXPORTER_OTLP_TRACES_HEADERS="Authorization=Bearer ak_..."
```

Protobuf and JSON are accepted, gzipped or not. LLM fields are read from the GenAI semantic conventions (`gen_ai.*`),
OpenLLMetry (`gen_ai.prompt.0.content`, …) and OpenInference (`llm.*`, `input.value`): model, tokens, cached tokens,
input and output messages. `session.id` (or `gen_ai.conversation.id`) becomes the session and `user.id` the user. Any
other attribute is kept in the span's metadata. A span whose status is ERROR is an error.

### Data retention and API keys

By default a project keeps its data forever. In **Admin**, a project's **Settings and keys** sets how many days to
keep its traces, logs and scores. Older data is deleted every hour, and right after you save. Prompts, datasets and
experiment runs are never deleted.

The same dialog lists the project's API keys by their first characters, and **Revoke** deletes one. The server that
handled the revoke rejects the key at once; other replicas reject it within a minute.

### Prompts: one source of truth

```python
klepsydra.create_prompt("qa", [{"role": "system", "content": "Answer in {{lang}}."},
                            {"role": "user", "content": "{{question}}"}], labels=["production"])

p = klepsydra.get_prompt("qa", label="production")     # cached 60 s; serves the cached copy if the server is down
chain = p.to_langchain() | llm                        # or p.compile(lang="Greek", question="...")
```

Each `create_prompt` makes a new immutable version. A label sits on one version at a time; promote with
`POST /v1/prompts/qa/labels {"version": 3, "labels": ["production"]}`.

System prompts are also captured automatically from traces, with no code: every model call whose input has a system
message saves it to the registry. The prompt is named after the LangGraph node (or `metadata={"klepsydra_prompt": "name"}`,
else the span name), and a new version is added only when the text changes. Text that is already in any prompt of
the project, such as one fetched with `get_prompt`, adds nothing. Keep variable content (the user's question, retrieved
documents) in the user message: a system prompt that changes on every call adds a version on every call.

### Datasets and experiments

```python
klepsydra.create_dataset("capitals", [{"input": "France", "expected_output": "Paris"}])

def polite(input, output, expected):         # your own evaluator: number, bool, or {"metric": number}
    return "please" in output.lower()

summary = klepsydra.run_experiment("capitals", task=lambda q: graph.invoke({"question": q})["answer"],
                                evaluators=[klepsydra.exact_match, klepsydra.contains, klepsydra.llm_judge("Is it correct?"), polite],
                                name="prompt-v3")
# {"items": 1, "avg_scores": {"exact_match": 1.0, "contains": 1.0, "llm_judge": 1.0, ...}, "cost": 0.0004, ...}
```

The task may be an async function: `task=my_async_fn` works as it is.

Built-in evaluators: `exact_match` (equal, surrounding whitespace ignored), `contains` (output contains the expected
output, ignoring case) and `llm_judge(criteria, model)` (the server's model grades 0 to 1). The first two skip items
with no expected output.

**From the UI, no code:** upload a dataset on the Datasets page (CSV with an `input` column, or several columns that
become an object input, plus an optional `expected_output` column; or JSON / JSONL of `{"input", "expected_output"}`).
On the dataset, **Run an experiment** runs a prompt version from Prompts over every item: the item's input fills the
prompt's `{{variables}}` (by key for an object input; a plain input fills a single variable). Tick exact match,
contains and/or LLM as a judge, with your own judging criteria. The run works in the background and the page fills in as
items finish. This needs a model provider on the server, set in `docker-compose.yml`. Every provider whose settings
are filled in is on, so one server can compare models across providers:

| Provider | Covers | Settings |
|---|---|---|
| `openai` | Any OpenAI-compatible API: OpenAI, xAI Grok, Gemini, Mistral, Groq, DeepSeek, OpenRouter, Together, Ollama, vLLM, LiteLLM, Azure AI Foundry models (`https://<resource>.openai.azure.com/openai/v1`), Bedrock's OpenAI endpoint | `LLM_BASE_URL`, `LLM_API_KEY` |
| `azure` | Azure OpenAI deployments | `AZURE_OPENAI_ENDPOINT`, `AZURE_OPENAI_API_KEY`, `OPENAI_API_VERSION` |
| `anthropic` | The Anthropic API; Claude on Azure AI Foundry with `ANTHROPIC_BASE_URL=https://<resource>.services.ai.azure.com/anthropic` | `ANTHROPIC_API_KEY`, `ANTHROPIC_BASE_URL` |
| `bedrock` | Any Amazon Bedrock model, through the Converse API | `AWS_REGION`, then `AWS_BEARER_TOKEN_BEDROCK` or `AWS_ACCESS_KEY_ID` + `AWS_SECRET_ACCESS_KEY` (+ `AWS_SESSION_TOKEN`); `BEDROCK_BASE_URL` for a VPC endpoint |

Write a model as `provider:model` to pick its provider, e.g. `bedrock:meta.llama3-3-70b-instruct-v1:0` or
`anthropic:claude-opus-5-5`. A bare model name goes to `LLM_PROVIDER`, or else to the first provider on, in the order
azure, openai, anthropic, bedrock.

On a run, **Compare with** sets a baseline run: each item shows the baseline's output and the score change, and the
**Worse** and **Better** filters list the items that regressed or improved. Experiment scores are also stored as
scores (source `run:<run name>`), so dashboards and alerts can chart them.

### Playground

The Playground page (module `playground`) tries a prompt on any configured model: write or load the chat messages,
fill their `{{variables}}`, pick a model, run. **Save as new version** stores the messages as the next version of a
prompt. With a trace module on, each run is a trace, so its cost shows with the rest. API: `POST /v1/playground`
`{"template", "variables", "model"}`.

### Review queues

A review queue (module `review`, needs `traces`) holds traces for people to score. A queue names its scores (each 0
to 1). Add traces with **Add to review** on a trace page, or **Add a sample**: N random traces of a time window,
optionally only failed or only OK ones. **Review** hands each reviewer the next free trace, held for them 15 minutes,
so two reviewers never score the same one. Scores are stored with source `review`, beside feedback and the judge.

### Alerts

An alert (module `alerts`) is a rule on any measure a dashboard can show, over the last hour to 90 days: for example
the `llm_judge` score average below 0.7, cost above $50 in 24 hours, or the log error rate above 5%. Rules are checked
every `KLEPSYDRA_ALERT_INTERVAL` seconds (default 60). When a rule starts or stops firing, Klepsydra posts to its
webhooks and emails its addresses through the SMTP settings. **Test** sends a test message and shows the value now.
An average, rate, percentile or score decides only over at least `KLEPSYDRA_ALERT_MIN_SAMPLES` items in its window
(default 10), so one failed trace out of three does not page anyone as a 33% error rate; with fewer the alert keeps
its state, and messages say how many items the value came from.
Admins manage alerts; members see them. With several replicas each alert is checked by one of them. **New alert** starts from a
template if you like: cost spike, error rate up, slow answers, app went quiet, judge score dropped, users unhappy, token
surge, log errors. Each fills in a common rule, which you then adjust.

A webhook is the URL the chat tool gives you; paste one or more, one per line. Nothing else to set up: the message
format comes from the URL.

| Service | Where to get the URL |
|---|---|
| Slack | App "Incoming Webhooks", add to a channel: `https://hooks.slack.com/services/…` |
| Discord | Channel settings, Integrations, Webhooks, New: `https://discord.com/api/webhooks/…` |
| Microsoft Teams | Channel, Workflows, "Send webhook alerts to a channel" (older name: "Post to a channel when a webhook request is received"; not the "from people in your org" ones, which need a Microsoft sign-in), or an older Incoming Webhook connector |
| Google Chat | Space, Apps & integrations, Webhooks: `https://chat.googleapis.com/v1/spaces/…` |
| Telegram | A bot from @BotFather, then `https://api.telegram.org/bot<token>/sendMessage?chat_id=<chat>` |
| ntfy (phone push) | `https://ntfy.sh/<topic>` or your own ntfy server (host starting with `ntfy.`) |
| Anything else (Mattermost, Rocket.Chat, your own service) | Any URL that accepts a POST of `{"text": ...}` |

### Masking sensitive data

`KLEPSYDRA_MASK` (built-in rules: `email`, `phone`, `card`, `ip`, `secret`, or `all`) and `KLEPSYDRA_MASK_PATTERNS`
(your own regular expressions, one per line) replace matching text before a span or log line is stored, captured as a
prompt or sent to the judge. Only string values are masked, so stored JSON stays valid. Off when both are empty.
`card` masks only numbers that pass the Luhn check, and `phone` only international numbers starting with `+`.

Every item is traced, the judge's reasoning included, so each experiment row links to its full trace. Runs of one
dataset sit side by side with their mean scores, cost and latency.

### Logs from any app

Klepsydra also keeps an app's ordinary logs, next to its traces. Send them to `POST /v1/logs` with the project's API key.
The endpoint accepts:

- OpenTelemetry logs over OTLP/HTTP, as protobuf or JSON. Set `KLEPSYDRA_OTLP_PROTOBUF=false` to accept JSON only.
- A JSON object, a JSON array, or `{"logs": [...]}`.
- NDJSON, or plain text with one message per line. A plain line's level is read from its first words (`INFO:`,
  `[ERROR]`, `… WARNING …`).

Bodies may be gzipped (`Content-Encoding: gzip`), as collectors send them by default.

Field names are read loosely. `ts`, `timestamp` and `@timestamp` all work, as RFC 3339 or as an epoch in s, ms, µs or ns.
The same goes for `level` / `levelname` / `severity`, `service` / `app`, and `message` / `msg` / `body`. Any other field
becomes an attribute. A `trace_id` links the line to its trace.

**From Python**, `klepsydra.init()` sends all of these, with no other setup:

- every `logging` record at INFO and up, `extra=` fields included;
- Python warnings;
- uncaught exceptions, with their traceback, from the main thread and from other threads.

```python
klepsydra.init(service="checkout")   # logs="DEBUG" for more; logs=False, or KLEPSYDRA_LOGS=false, for none
logging.getLogger(__name__).warning("card declined", extra={"order": 42})
```

What the app prints to its console does not change. A log written inside a traced span carries that span's trace id.
The **Logs** page filters by text, level, service, time and trace.

**From any Docker container**, with no code change: set `KLEPSYDRA_GELF_ADDR=0.0.0.0:12201` and
`KLEPSYDRA_GELF_PROJECT=<project id or name>` on Klepsydra, and publish port 12201 (UDP and TCP). Then point Docker's
built-in `gelf` log driver at it, for one container:

```sh
docker run --log-driver gelf --log-opt gelf-address=udp://<klepsydra host>:12201 my-app
```

or for every container on a host, in `/etc/docker/daemon.json`, then restart Docker:

```json
{ "log-driver": "gelf", "log-opts": { "gelf-address": "udp://<klepsydra host>:12201" } }
```

Each container's stdout and stderr arrive under its container name as the service. Lines that are JSON keep their
fields. `docker logs` keeps working (Docker 20.10 and later). GELF has no authentication, so keep the port on a private
network. Podman has no `gelf` driver: there, ship the logs with an agent such as Fluent Bit to `POST /v1/logs`.

### Move data

The **Move data** page (admins only) copies or moves projects (traces, logs, prompts and datasets) to:

- a file;
- another project here;
- another Klepsydra, through its URL and its `KLEPSYDRA_ADMIN_TOKEN`;
- Grafana Loki, Elasticsearch / Kibana, or any OpenTelemetry collector (Azure Monitor, Datadog and others sit behind one).

*Move* deletes the copied data from the source after the copy succeeds. The project itself and its keys stay. The same
panel imports an export file and pulls logs from Loki or Elasticsearch. API keys, users and members are never exported.

The same operations as calls, with the admin token or an admin session:

```sh
curl -H "Authorization: Bearer $KLEPSYDRA_ADMIN_TOKEN" "$HOST/admin/export?projects=<id>,<id>" -o backup.ndjson
curl -H "Authorization: Bearer $NEW_ADMIN_TOKEN" --data-binary @backup.ndjson "$NEW_HOST/admin/import"
```

| Method | Path | |
|---|---|---|
| GET | `/admin/export?projects=&traces=&logs=&config=` | NDJSON stream of the projects; each kind is on by default |
| POST | `/admin/import?into=<project id>` | load an export; without `into`, projects keep their ids and are created when missing. Importing twice changes nothing |
| POST | `/admin/transfer` | `{"projects": [...], "to": {"kind": "klepsydra\|loki\|elasticsearch\|otlp", "url", "into", "index"}, "headers": {...}, "mode": "copy\|move"}` |
| POST | `/admin/pull` | `{"from": {"kind": "loki", "url", "query"} \| {"kind": "elasticsearch", "url", "index"}, "into", "hours", "headers"}` |

### Dashboards

The **Dashboards** page holds dashboards made of cards, and each card holds diagrams. A diagram is a number, line,
stacked area, bars, ranked bars, donut or table. In **Edit** mode you can:

- drag cards and diagrams to move them, or use the arrow buttons;
- set each card's and diagram's width;
- build each diagram's data in a dialog with a live preview.

A diagram's data comes from a builder: the source (traces, spans or logs) and a measure (count, tokens, cost, latency
average/median/p95/p99, errors, error rate, users, sessions). It can be grouped by time or by a field (model, name,
kind, status, user, session; for logs: level, service, message), split into series and filtered. Diagrams always show
the project picked on the left. Every chart has a table view, and hovering it shows its values.

**Save card** keeps a card for reuse; **Add a saved card** puts a copy into any dashboard.

**Roles.** Every user has a role that picks the dashboards they start with: `admin` or `member` by their permission,
or a role an admin made. To make one, use **Role: …** on the Dashboards page, then **New role**. To give one to a user,
use the Dashboards column on the Admin page. In that role view, admins build the role's default dashboards.

A user who changes a role dashboard gets their own copy; the role's version stays as it is. **Go back to the role's
version** drops the copy. Users can also make dashboards of their own, which only they see.

Dashboards are a module (see [Modules](#modules)). When the module is off, its tables still exist, so turning it back
on loses nothing.

## Modules

Run only the parts you need. `KLEPSYDRA_MODULES` in `docker-compose.yml` takes a comma list of modules, or `all` (the
default). `-name` leaves one out.

| Module | What it adds |
|---|---|
| `traces` | `GET /v1/traces`, the Traces page and trace view |
| `sessions` | `/v1/sessions` and the Sessions page |
| `logs` | `/v1/logs`, the Logs page and the Docker (GELF) listener |
| `prompts` | `/v1/prompts` and the Prompts page |
| `datasets` | `/v1/datasets` and the Datasets page |
| `experiments` | runs, the LLM judge and the Experiments page; needs `datasets` |
| `playground` | `/v1/playground` and the Playground page |
| `review` | review queues and the Review page; needs `traces` |
| `dashboards` | dashboards, saved cards and roles; needs `traces`, `sessions` or `logs` |
| `alerts` | alert rules, their checker and the Alerts page; needs `traces`, `sessions` or `logs` |
| `transfer` | `/admin/export`, `/admin/import`, `/admin/transfer`, `/admin/pull` and the Move data page |
| `ui` | the web UI at `/`; leave it out to run the API only and build your own front end |

`POST /v1/ingest`, OTLP traces (`POST /v1/traces`), scores and model prices are on whenever `traces`, `sessions` or
`experiments` is. Sign-in, users, projects
and API keys are always on. A module that is off has no API routes (they answer 404) and no menu entry. Links into it
read as plain text. A module that is off also runs nothing in the background.

Everything else is off until configured: model providers, masking, alert emails (SMTP), shared live updates.

ClickHouse is contacted only if a module needs it, which is any of them except `prompts`, `datasets`, `playground`
and `ui`. So `KLEPSYDRA_MODULES=prompts,datasets,playground,ui` runs on Postgres alone. Remove the `clickhouse` service and its `depends_on`
from `docker-compose.yml` for that.

```yaml
KLEPSYDRA_MODULES: all,-ui              # the API only
KLEPSYDRA_MODULES: traces,sessions,ui   # tracing only
KLEPSYDRA_MODULES: logs,dashboards,ui   # a log viewer with dashboards
```

`GET /auth/config` lists the modules that are on, so a custom front end can adapt.

## API

All `/v1` calls take `Authorization: Bearer <project api key>` and only ever see that project's data.
The UI calls the same endpoints with its session cookie plus an `X-Klepsydra-Project` header, checked against the
user's projects.

| Method | Path | |
|---|---|---|
| POST | `/v1/ingest` | `{"spans": [...]}`: batch upsert by span id |
| GET | `/v1/traces?session_id=&limit=&offset=` | root spans with summed tokens, cost and `latency_s`. Filters: `q` (text in name, input, output, user, session), `status=ok\|error`, `since_h`, `min_latency`, `min_cost`. Sort: `sort=name\|session\|spans\|tokens\|cost\|latency\|start_time`, `dir=asc\|desc` (default newest first) |
| GET | `/v1/traces/{trace_id}` | all spans of a trace, and its scores |
| POST | `/v1/traces` | OpenTelemetry traces (OTLP/HTTP, protobuf or JSON; gzip accepted) |
| POST | `/v1/scores` | `{"trace_id", "name", "value", "comment", "span_id", "id", "source"}`: add or (with `id`) replace a score |
| DELETE | `/v1/scores/{id}` | delete a score |
| POST | `/v1/logs` | app logs: OTLP (protobuf or JSON), JSON, NDJSON or text lines; gzip accepted |
| GET | `/v1/logs` | newest first. Filters: `q` (text in message), `level` (comma list), `service`, `trace_id`, `hours`. Paging: `limit`, `offset` |
| POST | `/v1/query` | dashboards: `{"source": "traces\|spans\|logs", "measure", "by", "split", "hours", "filters": [{"field", "op": "eq\|ne\|contains", "value"}]}` gives `{"rows": [{"x", "s", "y"}], "step"}` |
| GET, POST | `/v1/dashboards` | a signed-in user's dashboards / create one (`role` for admins: a role's default) |
| PUT, DELETE | `/v1/dashboards/{id}` | save / delete; saving a role dashboard outside the admin's role view makes the user's copy |
| GET, POST, DELETE | `/v1/cards`, `/v1/cards/{id}` | saved cards |
| POST, DELETE | `/admin/roles`, `/admin/roles/{name}` | dashboard roles; `PUT /admin/users/{id}` takes `role` |
| GET | `/v1/sessions` | sessions with trace count, tokens, cost. Filters: `q` (session id), `since_h` (last activity), `min_cost`. Sort: `sort=session\|traces\|tokens\|cost\|duration\|first\|last`, `dir` (default latest activity first) |
| GET, POST | `/v1/prompts` | list / create a version |
| GET | `/v1/prompts/{name}?label=&version=` | one version (default: latest) |
| GET | `/v1/prompts/{name}/versions` | all versions |
| POST | `/v1/prompts/{name}/labels` | move labels to a version |
| GET, POST | `/v1/datasets` | list / create |
| GET | `/v1/datasets/{name}` | dataset with items |
| POST | `/v1/datasets/{name}/items` | `{"items": [{"input", "expected_output", "metadata"}]}` |
| GET, POST | `/v1/datasets/{name}/runs` | experiment runs with mean scores, cost, latency / create a run |
| GET | `/v1/runs/{id}` | run items with outputs and scores |
| POST | `/v1/runs/{id}/items` | `{"item_id", "trace_id", "output", "scores": {"name": number}}` |
| POST | `/v1/playground` | `{"template", "variables", "model", "prompt"}`: one model call; `{output, model, input_tokens, output_tokens, latency_s, trace_id}` |
| GET, POST | `/v1/review` | review queues with counts / create `{"name", "scores": [...]}` |
| POST | `/v1/review/{id}/items` | `{"trace_ids": [...]}` and/or `{"sample": n, "hours", "status": "error\|ok"}` |
| POST | `/v1/review/{id}/next` | the signed-in reviewer's next trace, `{"trace_id"}` (null when none is left) |
| POST | `/v1/review/{id}/items/{trace_id}` | `{"scores": {"name": 0..1}, "comment"}` or `{"skip": true}` |
| GET, POST | `/v1/alerts` | alerts / create (admins or a project API key): `{"name", "query": {"source", "measure", "hours", "filters"}, "op": "<\|>", "threshold", "webhook", "emails", "enabled"}` |
| PUT, DELETE | `/v1/alerts/{id}` | change / delete (admins or a project API key) |
| POST | `/v1/alerts/{id}/test` | the value now, and a test message (admins or a project API key) |
| GET, POST | `/v1/models` | model prices (USD per 1M tokens): `input_per_mtok`, `cached_input_per_mtok`, `output_per_mtok` |
| POST | `/v1/models/recompute` | reprice the project's stored spans; runs in the background |
| PUT | `/admin/projects/{id}` | `{"retention_days", "judge_sample_rate", "judge_criteria", "judge_model"}`: replaces the settings |
| GET | `/admin/projects/{id}/keys` | the project's keys: `id`, `prefix`, `created_at` |
| DELETE | `/admin/projects/{id}/keys/{key id}` | revoke a key |

A span: `id`, `trace_id`, `name`, `start_time` required; `parent_id`, `session_id`, `user_id`, `kind`
(span, chain, generation, tool, retriever), `model`, `input`, `output`, `metadata`, `error`, `end_time`,
`input_tokens`, `cached_input_tokens` (the part of `input_tokens` read from a prompt cache), `output_tokens`, `cost`
optional. Any language can send them, or use OpenTelemetry.

## Test

```sh
cd server && cargo test                                  # server unit tests: providers, AWS signing, masking, alerts
python sdk/python/tests/test_wrap.py                     # the SDK's OpenAI / Anthropic wrapper, no network
node sdk/typescript/test.mjs                             # the Node.js SDK, no network
KLEPSYDRA_HOST=http://127.0.0.1:3000 KLEPSYDRA_ADMIN_TOKEN=... python tests/e2e_test.py   # needs langgraph installed
python tests/upgrade_test.py before    # against the last release; then start this build on the same databases and:
python tests/upgrade_test.py after     # the old data, key and prompt must still be there
```

CI (`.github/workflows/ci.yml`) runs all of these on every pull request and every push to `develop` and `main`:
clippy with warnings as errors, the unit tests, both SDKs on their oldest supported versions, the UI script, the e2e
test against Postgres, ClickHouse and `tests/mock_llm.py`, and the upgrade from the image tagged `latest`.

`tests/auth_test.py` tests the method the server runs, so run it once per `KLEPSYDRA_AUTH_METHOD`
(`password`, `otp`, `azure`). Start the server with SMTP pointing at [Mailpit](https://mailpit.axllent.org) (`SMTP_TLS=none`, port 1025), and `AZURE_AUTHORITY` pointing at
`tests/mock_azure.py`, which plays the Entra token endpoint. Then:

```sh
KLEPSYDRA_HOST=... KLEPSYDRA_ADMIN_TOKEN=... KLEPSYDRA_ADMIN_EMAIL=... KLEPSYDRA_ADMIN_PASSWORD=... \
AZURE_TENANT_ID=<the GUID the server uses> MAILPIT=http://127.0.0.1:8025 python tests/auth_test.py
```

The e2e test also checks experiments run by the server when the server has a model: point `LLM_BASE_URL` at
`tests/mock_llm.py`, a fake OpenAI-compatible endpoint that answers predictably.

On Windows with Podman, use `127.0.0.1`, not `localhost`: connections to `::1` can hang.

## Release

Bump the version in `server/Cargo.toml` (and `Cargo.lock`), `sdk/python/pyproject.toml`, `sdk/typescript/package.json`
and the image pin in this README, merge to `main`, then tag it:

```sh
git tag v1.2.3 && git push origin v1.2.3
```

The tag publishes the image to [Docker Hub](https://hub.docker.com/r/dimitriskoytselis/klepsydra), the Python SDK to
[PyPI](https://pypi.org/project/klepsydra/) and the Node SDK to [npm](https://www.npmjs.com/package/klepsydra) (needs
the `NPM_TOKEN` secret). The PyPI and npm jobs fail if the tag and the package version differ; neither registry
accepts the same version twice.

## Versioning

Klepsydra follows [semantic versioning](https://semver.org). From 1.0.0 on, these are the public interface, and a
minor or patch release never breaks them:

- the HTTP API under `/v1` and `/admin`, and OTLP and GELF intake;
- the environment variables and module names in `docker-compose.yml` and `.env.example`;
- the Python and Node SDK functions documented here;
- stored data: an upgrade applies its migrations on startup and keeps every trace, score, prompt, dataset and key.
  CI checks this on every change by upgrading from the last release.

A breaking change waits for the next major version and is listed under "Breaking" in its release notes, with the steps
to move. Fields may be added to API responses in any release, so clients should ignore fields they do not know. The
UI's look and the internal ClickHouse and Postgres schemas are not part of the interface; downgrading is not supported.

## Known limits

- Session and run aggregates are computed on read (`FINAL` in ClickHouse); add rollups at very large scale.
- A revoked API key keeps working for up to a minute on the other server replicas (each caches keys for 60 s).
- The online judge's model call is a span inside the trace it grades, so a judged trace's cost includes the judge's.
- Bedrock takes static AWS keys from the environment (or a Bedrock API key), not instance or task roles.
- The SDK wrappers trace `create` calls only: Anthropic's `messages.stream()` helper and OpenAI's `.with_response()`
  are not traced. A streamed call is sent when its stream is read to the end or closed.
- A password an admin sets (for a new user or as a reset) is temporary: at the next sign-in the user must choose a new one before anything else works. Apart from that, users change their password only through "Create one or reset it", which needs SMTP.
- Transfers run inside the request. A very large one is limited by the proxy's timeout, so for those use export, then import.
- Live updates reach only the browsers on the replica that received the data, unless `KLEPSYDRA_LIVE_SHARED=true`.
- Paged lists show page 1 live; deep pages use `OFFSET`, so page 50,000 of traces is slower than page 1.
- Docker logs over GELF go to one project, the one in `KLEPSYDRA_GELF_PROJECT`.
- A change an admin makes to a role dashboard does not reach users who already have their own copy.
- `run_experiment` runs an async task with `asyncio.run` in its worker threads, so each item gets its own event loop.

## Licence

Apache-2.0. See [LICENSE](LICENSE).

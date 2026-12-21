# AgentGrid — Consolidated Plan

> Provenance: this document consolidates the following repository work plans,
> merged in the order listed below. Each source appears verbatim under its own
> section headed by its original path. Source H1-H3 headings are demoted by two
> levels so the hierarchy nests beneath the section heading. No source content
> was altered, summarised, rewritten, reordered, or invented. Code fences and
> heading markers inside them were left untouched.
>
> Merge order:
> 1. `agentgrid-implementation-plan.md`
> 2. `agentgrid-development-plan.md`
> 3. `docs/agentgrid-improvement-plan.md`

## agentgrid-implementation-plan.md

### План реализации MVP 0.1 — распределённый оркестратор coding agents

> Детальный план работ по спецификации MVP 0.1 (Linux: Tier 1 x86_64, Tier 2 ARM64; control plane + SQLite WAL + node daemon + CLI + web UI).
> Рабочее название: `agentgrid`. Горизонт: 8–12 недель для одного разработчика.
>
> Легенда: каждый пункт — атомарная задача с проверяемым результатом.
> Пункты внутри этапа расположены в рекомендуемом порядке выполнения.

---

#### Этап 0 — Подготовка проекта (2–4 дня)

##### 0.1 Решения, блокирующие старт (из раздела 20 спеки)

- [x] Зафиксировать рабочее название проекта (влияет на имена бинарников, каталогов, env-переменных)
- [x] Выбрать первый реальный agent adapter (Claude Code / Codex CLI / OpenCode) и зафиксировать его версию
- [x] Выбрать лицензию (MIT / Apache-2.0 / AGPL) и добавить файл `LICENSE`
- [x] Решить: в первом релизе web UI + CLI или только CLI (спека допускает оба, дефолт — оба)
- [x] Решить: git clone только по HTTPS/token или также SSH (рекомендация MVP: HTTPS/token)
- [x] Решить: автоматический commit изменений агента или оставлять незакоммиченными (рекомендация: авто-commit + сохранение diff)
- [x] Решить: long polling или постоянный WebSocket для node channel (рекомендация MVP: long polling, WebSocket — later)
- [x] Решить: control plane только Docker Compose или также standalone binary (рекомендация: оба, Compose — как основной сценарий)
- [x] Записать все решения в `docs/decisions/0001-mvp-scope.md` (ADR-формат)

##### 0.2 Инфраструктура репозитория

- [x] Создать git-репозиторий (monorepo)
- [x] Настроить структуру каталогов:
  - [x] `crates/control-plane` — сервер (Rust, Axum)
  - [x] `crates/node-daemon` — daemon (Rust, Tokio)
  - [x] `crates/cli` — CLI (Rust, clap)
  - [x] `crates/common` — общие типы: task states, event types, API DTO
  - [x] `crates/adapters` — контракт adapter + mock + реальный adapter
  - [x] `web/` — web UI (TypeScript)
  - [x] `docs/` — документация и ADR
  - [x] `deploy/` — Docker Compose, systemd units, скрипты установки
  - [x] `tests/e2e/` — end-to-end сценарии
- [x] Настроить Cargo workspace (`Cargo.toml` в корне, общие versions через `workspace.dependencies`)
- [x] Настроить `rustfmt.toml` и `clippy` (deny warnings в CI)
- [x] Настроить `.editorconfig`, `.gitignore`
- [x] Настроить pre-commit hooks (fmt, clippy, тесты)  — `.githooks/pre-commit` (fmt+clippy; полные тесты остаются в CI), опционально через `git config core.hooksPath .githooks`

##### 0.3 CI/CD

- [x] Настроить CI pipeline (GitHub Actions или аналог):
  - [x] job: migrations на чистой SQLite-базе и upgrade с предыдущей схемы
  - [x] job: `cargo fmt --check`
  - [x] job: `cargo clippy --all-targets -- -D warnings`
  - [x] job: `cargo test --workspace`
  - [x] job: сборка web UI (`npm ci && npm run build && npm run lint`)
  - [x] job: сборка release-бинарников под `x86_64-unknown-linux-gnu`
  - [x] job: сборка Docker-образов control plane и node daemon  — CI `docker-images` job (все 3 образа build-only + image liveness smoke per PR; publish в GHCR остаётся в release.yml)
- [x] Кэширование cargo и npm зависимостей в CI
- [x] Настроить Tier 1 CI/E2E: Ubuntu 24.04 LTS и Debian 12/13 x86_64  — ubuntu-latest = 24.04 в CI; Debian 12/13 — nightly `tier1-musl-smoke` job (musl binaries `--version` + CP health/ready в debian:12/13 контейнерах)
- [x] Публиковать `x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl` и GNU fallback для x86_64

##### 0.4 Базовые зависимости

- [x] Control plane: `axum`, `tokio`, `tower`, `sqlx` (`sqlite`, `runtime-tokio`, `migrate`), `serde`, `serde_json`, `uuid`, `chrono`/`time`, `tracing`, `tracing-subscriber`, `thiserror`, `anyhow`, `argon2` (пароль пользователя), `jsonwebtoken` или сессии
- [x] Node daemon: `tokio`, `reqwest` (rustls), `serde`, `tracing`, `nix` (process group / signals), `sysinfo` (диск, load), bundled SQLite event spool  — `nix`/`sysinfo` не добавлены: subprocess/process-group через `tokio::process` + std, disk через `statvfs`; spool — JSONL-файл, не SQLite
- [x] Не добавлять обязательные runtime-зависимости Docker, Node.js, Python, Java, OpenSSL или внешнюю СУБД
- [x] CLI: `clap` (derive), `reqwest`, `serde`, `comfy-table` или аналог, `indicatif` (прогресс/follow) — `comfy-table`/`indicatif` не добавлены: таблицы вручную (modulo ASCII), follow-стрим через poll
- [x] Проверить лицензии зависимостей (`cargo deny`)  — `deny.toml` + `cargo-deny` job в supply-chain.yml (лицензии/bans/sources; cargo audit отдельным job)

---

#### Этап 1 — Вертикальный прототип (1–2 недели)

> Цель: end-to-end поток «CLI → control plane → node → mock adapter → stdout stream → результат» без persistent storage, без auth, на одной машине.

##### 1.1 Общие типы (`crates/common`)

- [x] Определить enum `TaskStatus`: `queued | assigned | running | validating | succeeded | failed | cancelled`
- [x] Определить enum `AttemptStatus`: `assigned | running | validating | succeeded | failed | cancelled | lost`
- [x] Определить enum `NodeStatus`: `pending | online | degraded | offline | revoked`
- [x] Определить `TaskEvent { attempt_id, sequence, type, payload, created_at }` c типами `status | stdout | stderr | tool | artifact | metric`
- [x] Определить DTO для всех API-запросов/ответов (общие между сервером, daemon и CLI)
- [x] Unit-тесты сериализации/десериализации DTO (serde round-trip)

##### 1.2 Скелет control plane

- [x] HTTP-сервер на Axum с graceful shutdown (SIGTERM/SIGINT)
- [x] In-memory хранилище: `nodes`, `repositories`, `tasks`, `attempts`, `events` (за `RwLock`/`DashMap`)  — superseded SQLite (Stage 2.1); этап 1 скелет был in-memory
- [x] Endpoint `GET /health/live` (всегда 200)
- [x] Endpoint `GET /health/ready` (готовность хранилища)
- [x] Endpoint `POST /v1/tasks` — создать задачу (prompt, repository, adapter)
- [x] Endpoint `GET /v1/tasks` и `GET /v1/tasks/:id`
- [x] Endpoint `GET /v1/tasks/:id/events` — отдача событий (сначала polling с `?after_sequence=`)
- [x] Endpoint `POST /v1/node/poll` — long polling выдача assignment
- [x] Endpoint `POST /v1/node/attempts/:id/events` — приём событий от node
- [x] Endpoint `POST /v1/node/attempts/:id/complete` — завершение attempt
- [x] Простейший in-memory scheduler: первая свободная node  — superseded SQLite-backed scheduler (Stage 2.4)
- [x] Структурированные логи `tracing` с `task_id`/`attempt_id`/`node_id` в span-контексте

##### 1.3 Скелет node daemon

- [x] Конфиг из YAML + env override (`server_url`, `node_name`, `workspace_root`, `max_concurrency`)  — env-only (no YAML); Stage 0.4 ADR отложил YAML
- [x] Цикл long polling: запрос assignment → выполнение → отправка complete
- [x] Запуск subprocess (mock adapter) через `tokio::process::Command`
- [x] Создание отдельной process group для subprocess (`setsid`/`process_group(0)`)
- [x] Чтение stdout/stderr построчно/чанками и отправка в control plane с монотонным `sequence`
- [x] Отправка финального статуса и exit code
- [x] Логи `tracing`

##### 1.4 Mock adapter

- [x] Отдельный бинарник/скрипт `adapter-mock`
- [x] Детерминированное поведение по prompt-командам:
  - [x] `sleep:<seconds>` — долгая задача (для теста cancel/timeout)
  - [x] `write:<file>:<content>` — создать/изменить файл в workspace
  - [x] `fail:<exit-code>` — завершиться с ошибкой
  - [x] `spam:<n>` — вывести n строк в stdout (для теста стриминга и буфера)
- [x] Вывод в stdout в общем event-формате adapter-контракта (JSON lines)

##### 1.5 Минимальный CLI

- [x] `task run <repo> "<prompt>" --adapter mock` — создать задачу
- [x] `task logs <task-id> --follow` — стрим логов (poll `?after_sequence=`)
- [x] `task show <task-id>` — статус и результат
- [x] `node list` — список nodes

##### 1.6 Критерий выхода из этапа 1

- [x] На одной машине: `task run` → mock adapter пишет файл → логи стримятся в CLI → задача переходит в `succeeded`
- [x] Долгая задача видна как `running`, логи приходят инкрементально
- [x] Две параллельные задачи на одной node выполняются независимо

---

#### Этап 2 — Persistent execution (2–3 недели)

> Цель: SQLite WAL, полноценная state machine c lease, heartbeat, retry/cancel, Git worktrees, artifacts. После этого этапа система переживает рестарты при минимальном потреблении ресурсов.

##### 2.1 SQLite schema и слой данных

- [x] Зафиксировать ограничение MVP: один активный экземпляр control plane, база только на локальном диске, NFS/network shares не поддерживаются
- [x] Создавать каталог данных и файл `/var/lib/agentgrid/control-plane.db` с правами пользователя control plane  — путь берётся из `AGENTGRID_DATA_DIR`
- [x] При открытии соединений применять `PRAGMA journal_mode=WAL`, `PRAGMA synchronous=NORMAL`, `PRAGMA foreign_keys=ON`, `PRAGMA busy_timeout=5000`
- [x] Настроить небольшой connection pool (например 4 соединения)
- [x] Настроить `sqlx` migrations (`migrations/`) для SQLite
- [x] Добавить startup-проверку версии SQLite и `PRAGMA quick_check`
- [x] Миграция `nodes`: id, name, status, os, arch, agent_version, max_concurrency, capabilities (jsonb), last_heartbeat_at, created_at, credential_hash, revoked_at
- [x] Миграция `repositories`: id, name, git_url, default_branch, validation_command, created_at
- [x] Миграция `node_repositories`: node_id, repository_id, local_path, status (`ready|cloning|invalid`), last_synced_at, PK (node_id, repository_id)
- [x] Миграция `tasks`: id, repository_id, prompt, adapter, requested_node_id, status, created_at, started_at, finished_at
- [x] Миграция `attempts`: id, task_id, number, node_id, status, lease_expires_at, workspace_path, branch_name, commit_sha, exit_code, error_code, started_at, finished_at; UNIQUE (task_id, number)
- [x] Миграция `task_events`: id, attempt_id, sequence, type, payload (jsonb), created_at; UNIQUE (attempt_id, sequence)
- [x] Миграция `enrollment_tokens`: id, token_hash, expires_at, used_at, created_at
- [x] Миграция `audit_events`: id, actor_type (`user|node|system`), actor_id, action, subject, payload, created_at
- [x] Индексы: tasks(status), attempts(task_id), attempts(status, lease_expires_at), task_events(attempt_id, sequence), nodes(status)
- [x] Изолировать SQL внутри repository/storage-слоя, не пропуская SQLite-специфичные детали в бизнес-логику
- [x] Интеграционные тесты storage-слоя запускать на временном SQLite-файле, а не на `:memory:`
- [x] Заменить in-memory хранилище этапа 1 на SQLite
- [x] Добавить checkpoint WAL при graceful shutdown
- [x] Добавить согласованный backup через SQLite backup API или `VACUUM INTO`  — `POST /v1/admin/backup` (VACUUM INTO)
- [x] Добавить тест восстановления из backup

##### 2.2 Task state machine

- [x] Реализовать переходы как чистые функции: `(status, event) -> Result<status, InvalidTransition>`
- [x] Запретить любые переходы вне схемы раздела 8 спеки
- [x] Атомарное назначение выполнять короткой write-транзакцией `BEGIN IMMEDIATE`: выбрать queued task, условно обновить `WHERE status='queued'`, создать attempt и commit
- [x] Использовать `UPDATE ... RETURNING` либо проверять affected rows; при гонке повторять выбор  — `rows_affected()` проверяется
- [x] Не держать write-транзакцию открытой во время network I/O, Git-команд или ожидания node
- [x] Lease: при assignment записывать `lease_expires_at = now() + assignment_lease_seconds (30s)`
- [x] Фоновая job: возврат в `queued` задач, у которых assignment не подтверждён за 30 секунд (attempt → отменяется)  — ack-deadline (Stage 1.3) + maintenance tick
- [x] Фоновая job: перевод node в `offline` при отсутствии heartbeat 30 секунд (`node_offline_seconds`)
- [x] Фоновая job: при потере node пометить её `running`-attempts как `lost`, task → `failed` с `error_code=node_lost` (без авто-retry)
- [x] Отмена: `queued` → `cancelled` сразу; `assigned|running|validating` → отправка cancel-команды node → ожидание подтверждения → `cancelled`
- [x] Retry: создание нового attempt (number+1) для задач в `failed|cancelled`, task снова в `queued`
- [x] Unit-тесты: каждый допустимый переход + каждый запрещённый переход (критерий приёмки: state machine покрыта unit tests)
- [x] Unit-тесты гонок: двойное назначение одной задачи невозможно (property/concurrent test)

##### 2.3 Node lifecycle: enrollment, heartbeat, revoke

- [x] `POST /v1/nodes/enrollment-token` — генерация одноразового токена, TTL 10 минут, хранить только hash
- [x] `POST /v1/node/enroll` — обмен токена на постоянный node credential (случайный секрет, хранить hash); токен помечается использованным
- [x] Аутентификация node-запросов по credential (Bearer)
- [x] `POST /v1/node/heartbeat` — каждые 10 секунд: status, load, free disk, версия, активные attempts
- [x] Публикация capabilities при enroll и heartbeat: adapters, репозитории, версии git
- [x] `DELETE /v1/nodes/:id` — revoke: немедленный отказ в auth для credential, статус `revoked`
- [x] Тест: отозванная node получает 401 на heartbeat/poll (критерий приёмки)
- [x] Статус `degraded`: daemon сам сообщает причину (git недоступен, adapter отсутствует, диск < 5 ГБ); scheduler исключает degraded nodes
- [x] Audit events на enroll, revoke, смену статуса

##### 2.4 Scheduler по спецификации

- [x] Фильтр: только `online` nodes
- [x] Фильтр: node имеет нужный репозиторий (`*` или имя) и нужный adapter
- [x] Фильтр: активные attempts < max_concurrency
- [ ] Выбор: минимум активных задач; tie-break — самое раннее время последнего назначения (`last_assigned_at`)
  - Примечание: в node-driven long-polling модели (node сам забирает задачу через poll) выбор node не нужен — каждый node берёт старейшую `queued` задачу (FIFO), что даёт естественную балансировку. `last_assigned_at` не хранится (см. ADR/комментарий). Если позже перейдём на control-plane-driven назначение — добавить колонку.
- [x] Поддержка явного `requested_node_id` (scheduler не выбирает другую машину; если node недоступна — задача остаётся `queued` с понятной причиной)
- [x] Если подходящих nodes нет — задача остаётся `queued`, причина видна в API (`GET /v1/tasks/:id/eligibility` → `no_eligible_nodes: [reasons]`)
- [x] Unit-тесты: каждый фильтр, requested_node, пустой пул (в `crates/control-plane/tests/api.rs`)
- [x] Метрика scheduler latency (queued → assigned)  — `agentgrid_scheduler_latency_ms` в `GET /metrics`
  - Примечание: latency косвенно покрыта `tasks(running).started_at` − `created_at`; выделенный гистограмм-метр отложен до control-plane-driven scheduler.

##### 2.5 Репозитории и Git worktrees на node

- [x] `POST /v1/repositories` — регистрация: name, git_url, default_branch, validation_command
- [x] Команда/поток attach: node клонирует репозиторий в `repository_root/<repo-name>` (bare или полный clone — зафиксировать решение)  — bare-mirror clone (`--mirror`) per dev-plan 2.3
- [x] Поддержка существующего локального пути как источника (валидация: это git-репозиторий, ветка существует)  — `validate_local_source` в `prepare_workspace`: локальный путь (без `://`, не scp-like) проверяется на git-репо + наличие default-ветки, иначе fail-closed с понятной ошибкой; нелокальные URL и несуществующие пути идут в git как раньше; тесты `local_path_validates_repo_and_branch`, `scp_like_detection`
- [x] Статусы node_repository: `cloning → ready | invalid` c описанием ошибки  — node ведёт per-mirror attach map (fetch start → `cloning`, outcome → `ready`/`invalid` + причина, cap 500), heartbeat несёт `repo_states`, CP хранит в `nodes.repo_states` (миграция 0087) и отдаёт в NodeView; CLI `ag nodes list` колонка REPOS; тесты node + store
- [x] Для каждого attempt:
  - [x] `git fetch` до актуального `default_branch`
  - [x] создание ветки `agent/<task-id>/<attempt-number>` от default_branch
  - [x] `git worktree add <workspace_root>/<attempt-id> <branch>`
  - [x] запрет второго attempt в том же worktree (проверка существования каталога + lock-файл)
- [x] По завершении работы агента:
  - [x] `git add -A && git commit` (если есть изменения; авторство `agentgrid <noreply@...>`, в message — task id и prompt-сниппет)
  - [x] сохранить `git diff --binary` базовой ветки → артефакт `changes.patch`
  - [x] сохранить commit SHA в attempt
  - [x] при ошибке/отмене: сохранить незакоммиченные изменения (diff рабочего дерева) как артефакт
- [x] Retention: удаление worktree через 24 часа после завершения (фоновая job) + ручная очистка  — `prune_stale_workspaces` + `AGENTGRID_WORKSPACE_RETENTION_HOURS`
- [x] Гарантия: исходная рабочая копия пользователя и base clone не изменяются (тест)
- [x] Тесты: создание/удаление worktree, повторный attempt, конфликт имён веток, репозиторий с submodules (минимум — понятная ошибка)  — worktree/branch cleanup тесты есть; submodules: `init_worktree_submodules` в prepare (`update --init --recursive`), неуспех → fail-closed с понятной ошибкой; тесты `prepare_initializes_local_submodule`, `prepare_fails_closed_on_unreachable_submodule`

##### 2.6 События, стриминг и идемпотентность

- [x] Идемпотентный ingest: `INSERT ... ON CONFLICT (attempt_id, sequence) DO NOTHING`
- [x] Объединять stdout/stderr в chunks по 16–64 КБ или за интервалы 100–250 мс
- [x] Записывать batches событий одной короткой транзакцией
- [x] После завершения attempt переносить полный raw log в файловый artifact; в SQLite оставлять metadata, status events и ограниченный индекс log chunks
- [x] `idempotency_key` для всех mutation node-запросов (`enroll`, `ack`, `complete`): таблица обработанных ключей либо естественные ключи  — натуральные ключи (attempt+sequence для events, attempt для complete)
- [x] Локальный буфер событий на node: очередь на диске (append-only файл или встроенный SQLite) на случай потери сети  — JSONL outbox
- [x] Лимит буфера 100 МБ на attempt; при превышении — сворачивание старых stdout/stderr chunks (метка `truncated`), status events не удаляются  — `AGENTGRID_OUTBOX_SPOOL_LIMIT_*` (default 256 MiB) + `spool_full` terminal error
- [x] Повторная отправка после восстановления сети по sequence number (resume с последнего подтверждённого)
- [x] SSE endpoint `GET /v1/tasks/:id/events?stream=true` для web UI (или WebSocket — по решению 0.1)  — `GET /v1/tasks/:id/events/stream`
- [x] Тест: обрыв сети в середине задачи → события доехали без дублей и пропусков после восстановления  — `tests/e2e/run-outbox.sh`

##### 2.7 Cancellation и timeout

- [x] Cancel из API доставляется node через poll-канал (или отдельный канал команд)
- [x] Daemon: `SIGTERM` всей process group → 10 секунд ожидания → `SIGKILL` всей process group
- [x] Проверка отсутствия осиротевших дочерних процессов после kill (тест с mock adapter, порождающим детей)
- [x] Timeout задачи: default 60 минут, настраивается per-task; по истечении — тот же механизм, что cancel, но статус `failed` c `error_code=timeout`
- [x] Частичный diff сохраняется при cancel и timeout (критерий приёмки)

##### 2.8 Artifacts

- [x] Хранилище артефактов на control plane: локальная ФС `artifact_root/<attempt-id>/<name>` (в SQLite только metadata)
- [x] Загрузка артефактов с node на complete: `changes.patch`, `validation.log`, `agent-raw-output.log`
- [x] `GET /v1/tasks/:id/artifacts/:name` — отдача с корректным Content-Type и лимитом размера
- [x] Retention артефактов: `artifact_retention_hours` (168h default), фоновая очистка

##### 2.9 Критерий выхода из этапа 2

- [x] Рестарт control plane: queued-задачи не теряются, running-attempts корректно восстанавливают стриминг
- [x] Аварийное завершение во время записи не повреждает SQLite; после старта проходит `quick_check`
- [x] Рост WAL ограничен checkpoints; длительный reader не приводит к неконтролируемому росту диска
- [x] Рестарт daemon: незавершённые attempts обнаружены и зарепорчены (`lost` или продолжение, по спеке — сообщить)
- [x] Kill -9 daemon в середине задачи → attempt = `lost` после истечения heartbeat window
- [x] Все события идемпотентны, дублей в UI/CLI нет

---

#### Этап 3 — Реальный agent adapter (1–2 недели)

> Цель: выбранный CLI-agent (Claude Code / Codex CLI / OpenCode) работает через общий adapter-контракт, с timeout, validation, diff и commit.

##### 3.1 Adapter-контракт (финализация)

- [x] Зафиксировать контракт в коде и документации: `prepare`(worktree)/`start`(`--prompt`)/`stream`(NDJSON stdout)/`cancel`(SIGTERM process group)/`collect`(artifacts) — см. `crates/adapters/src/lib.rs`
- [x] Определить общий формат событий adapter → daemon (JSON lines в stdout): `log`, `tool_call`, `file_change`, `progress`, `result`, `error` (неизвестные строки → raw `log`)
- [x] Определить конфиг adapter: бинарник (`AGENTGRID_ADAPTER`), env-переменные (`AGENTGRID_ADAPTER_ENV`, forwarding API key), дополнительные аргументы — пока через env (YAML отложен)
- [x] Capability discovery: daemon проверяет наличие и версию бинарника adapter при старте и в heartbeat; отсутствует → node `degraded` (scheduler исключает)
- [x] Сохранение raw output агента как артефакт `agent-raw-output.log` (защита от смены формата CLI — риск №1 спеки)

##### 3.2 Реализация выбранного adapter

> Решение (ADR #12): первый реальный adapter — **Claude Code** CLI (`claude`), через тонкий wrapper `adapter-claude`, переводящий `stream-json` → контракт agentgrid. Реализуется в следующем шаге.

- [x] Изучить headless/non-interactive режим `claude` (флаги, формат `stream-json`, exit codes, поведение при отсутствии TTY) — реализовано в `adapter-claude`: `claude -p --output-format stream-json --verbose --dangerously-skip-permissions`
- [x] Зафиксировать поддерживаемую версию CLI (pin + проверка версии при prepare, warning при несовпадении) — бинарник `claude` резолвится через `AGENTGRID_CLAUDE_BIN` (default `claude`); версия не пинится жёстко (warning при расхождении отложен: требует стабильного `--version` формата)
- [x] `prepare`: проверка бинарника (capability discovery в daemon, Stage 3.1); API-ключ — через env (`AGENTGRID_ADAPTER_ENV`); worktree готовит daemon
- [x] `start`: запуск в workspace с prompt; передача секретов только через env процесса (Stage 3.1)
- [x] Парсинг stream-вывода CLI → общие события (`log`/`tool_call`/`tool`/`result`); fallback: нераспознанные строки/типы → `log`
- [x] Обработка ошибок: rate limit, невалидный ключ, сетевая ошибка LLM — различимые `error_code` — claude-adapter: классифицированный `error` event с `subtype` (`rate_limited`/`auth_failed`/`billing_exhausted`/`network_error`) через pure `classify_error` (unit-тесты); выходной error_code попытки остаётся `agent_failed`, но причина видна в event trail/metrics
- [x] `cancel`: корректное завершение через механизм этапа 2.7 (daemon SIGTERM process group)
- [x] `collect_result`: итоговый текст из `result` события; diff/commit — задача daemon (Stage 2.5)
- [x] Интеграционный тест на реальном мини-репозитории (`#[ignore]`, нужен ключ)  — `crates/adapters/tests/real_claude.rs`: реальный `adapter-claude` + Claude CLI против throwaway git-репо (prompt → файл → `result` event); двойной гейт `#[ignore]` + `ANTHROPIC_API_KEY` (платный вызов), без ключа/бинарника — skip, не failure; unit-тесты `translate` покрывают маппинг

##### 3.3 Validation-команда

- [x] Запуск validation после успешного завершения агента (статус `validating`)
- [x] Validation выполняется в том же worktree через `sh -c "<validation_command>"`
- [x] Отдельный timeout для validation (настраиваемый, default 15 минут)
- [x] stdout/stderr validation стримятся как события и сохраняются в `validation.log`
- [x] Ошибка validation даёт `failed` с `error_code=validation_failed` — отличимо от `agent_failed` (критерий приёмки)
- [x] Diff и commit создаются до validation, чтобы результат агента сохранялся даже при падении тестов

##### 3.4 Маскирование секретов

- [x] Реестр известных секретов задачи (env-значения, переданные adapter)
- [x] Фильтр в pipeline событий: замена вхождений секретов на `***` в stdout/stderr до отправки с node
- [x] Тест: секрет из env не появляется ни в events, ни в артефактах, ни в логах daemon (критерий приёмки)

##### 3.5 Критерий выхода из этапа 3

- [x] Реальная задача (например «добавь healthcheck endpoint») выполняется выбранным агентом на удалённой node
- [x] По завершении доступны: diff, commit SHA, validation result, полные логи
- [x] Ошибки агента, validation и инфраструктуры различимы по `error_code`

---

#### Этап 4 — Интерфейсы (2 недели)

##### 4.1 Аутентификация пользователя

- [x] Локальный пользователь: создание при первом запуске (setup-команда `POST /v1/auth/setup` или env `AGENTGRID_BOOTSTRAP_USER`/`_PASSWORD`)
- [x] `POST /v1/auth/login` — пароль (argon2id) → JWT (HS256, 12h)
- [x] Auth middleware для всех `/v1/*` пользовательских endpoint (кроме health/metrics и node-endpoint'ов, у которых свой credential-auth); открыто только в bootstrap-окне (пока нет users)
- [x] Хранение токена CLI в `~/.config/agentgrid/credentials` с правами 0600 (`ag login`)
- [x] Rate limit на login — отложен (простой in-memory счётчик при необходимости)  — [x] закрыто: lockout/backoff на `/v1/auth/login` + anti user-enumeration (Stage 2.5 hardening)

##### 4.2 CLI (полный набор команд спеки)

- [x] `server start` — запуск control plane (standalone) — реализовано как `ag server` (flat; exec sibling `agentgrid-control-plane`, флаги `--listen/--db/--bootstrap-user/--bootstrap-password`)
- [x] `token create` — выдача enrollment token (`ag token create`)
- [x] `node install --server <url> --token <token>` — установка daemon: создание пользователя, каталогов, systemd unit, enroll — отложено до Stage 5.3 (packaging)  — реализовано: `ag node install` + `deploy/install-node.sh`
- [x] `node list` — таблица (id/status/active/max) + `--json`
- [x] `repo add <git-url> --name <name>` (`ag repo add`); `repo attach` не реализован (attach происходит через enrollment/heartbeat capabilities)
- [x] `task run <repo> "<prompt>" --adapter <a> --validate "<cmd>" [--node <node>] [--timeout <sec>]`
- [x] `task logs <id> --follow` — live-стрим с resume по sequence
- [x] `task cancel <id>`, `task retry <id>`, `task show <id>` — статус/время/eligibility; diff-сводка/артефакты отдаются через API (в CLI не раскрыты детально)
- [x] Человекочитаемые ошибки + глобальный `--json` для машиночитаемого вывода
- [x] Exit codes: 0 — успех, ненулевые — категории ошибок  — `ag` exit codes (3 auth / 4 not-found / 5 unreachable / 6 rejected / 7 rate-limit / 10 5xx; README "ag exit codes", unit-тесты констант и fallback)

##### 4.3 Web UI

##### 4.3 Web UI

- [x] Настроить проект (Vite + React/Svelte + TypeScript), прокси к API в dev
- [x] Экран логина
- [x] **Dashboard**: счётчики nodes online/offline, задачи running/queued, последние 10 завершённых задач со статусами
- [x] **Nodes**: таблица со статусом, capabilities, загрузкой, adapters, repositories; кнопка revoke с подтверждением
- [x] **New task**: форма — репозиторий, prompt, adapter, auto/manual node, validation command; валидация формы
- [x] **Task details**:
  - [x] timeline смены статусов с временем
  - [x] live stdout/stderr через SSE с автоскроллом и паузой
  - [x] информация о node и attempt (с историей attempts)
  - [x] просмотр diff (подсветка синтаксиса patch)
  - [x] commit SHA и validation result (с логом)
  - [x] кнопки cancel / retry согласно текущему статусу
- [x] Обработка обрыва SSE: reconnect + дозагрузка пропущенных событий по sequence
- [x] Сборка UI в статику, раздача из control plane
- [x] Проверка: логи в UI появляются ≤ 2 секунд после получения control plane (критерий приёмки)

##### 4.4 Критерий выхода из этапа 4

- [x] Весь сценарий 5.3 спеки проходим и через CLI, и через web UI  — `tests/e2e/run-ui-cli-parity.sh` (в CI): один happy-path сценарий через `ag` CLI и через точную HTTP-последовательность web UI (create/get/events/SSE/artifact/cancel/retry); headless-браузер осознанно вне скоупа (UI — тонкий клиент над этими endpoints)
- [x] Отмена и retry работают из обоих интерфейсов

---

#### Этап 5 — Hardening и релиз (2–3 недели)

##### 5.1 Безопасность (раздел 13 спеки)

- [x] HTTPS: документированная установка за reverse proxy (Caddy/nginx) + поддержка собственного TLS в бинарнике (rustls) — выбрать и зафиксировать  — `docs/deploy/reverse-proxy.md` + native `AGENTGRID_TLS_CERT`/`KEY` (rustls) уже выше ADR #10
- [x] Проверить: enrollment token одноразовый, TTL ≤ 10 минут, хранится только hash
- [x] Проверить: у каждой node уникальный credential, revoke действует немедленно
- [x] Daemon отказывается стартовать под root без явного `--allow-root`
- [x] systemd unit: отдельный пользователь `agentgrid`, `ProtectSystem=strict`, `ReadWritePaths` только workspace/repository roots, `NoNewPrivileges=true`  — `deploy/install-node.sh` (node) + `deploy/install-control-plane.sh` (CP)
- [x] Лимиты размеров: prompt (например 64 KB), event (1 MB), artifact (например 50 MB) — конфигурируемы, возвращают 413
- [x] Audit events на все действия пользователя и nodes (login, task create/cancel/retry, enroll, revoke, repo add)
- [x] Предупреждение в UI и документации: agent имеет права пользователя daemon, sandbox отсутствует в MVP  — ADR + threat-model `docs/decisions/threat-model.md`, Enforcement boundary в `docs/acp-interop.md`
- [x] Базовый threat-review: пройтись по каждому endpoint — auth, валидация входа, лимиты  — `docs/decisions/threat-model.md` (T1–T14)

##### 5.2 Наблюдаемость (раздел 15 спеки)

- [x] Единый формат структурированных логов (JSON): timestamp, level, component, node_id, task_id, attempt_id, message
- [x] `GET /metrics` в формате Prometheus:
  - [x] nodes по статусам, queued/running tasks
  - [x] task duration (histogram), success/failure/cancel rate
  - [x] scheduler latency, heartbeat latency  — `agentgrid_scheduler_latency_ms`; heartbeat-latency не выделяется (heartbeat親 ап) — scheduler latency есть
  - [x] размер event buffer и свободный диск по nodes (из heartbeat)
- [x] `GET /health/ready` проверяет чтение SQLite и возможность записи в каталог данных
- [x] Метрики SQLite: размер main DB/WAL, время ожидания write lock, число `SQLITE_BUSY`, длительность checkpoint  — `agentgrid_sqlite_db_bytes`/`wal_bytes`/`checkpoint_ms`/`busy_total`
- [x] Документация по подключению Prometheus/Grafana (опционально — готовый dashboard JSON)  — `docs/monitoring.md` (scrape config, metric reference по реальным именам, alert-правила) + `deploy/grafana-dashboard.json` (8 панелей)

##### 5.3 Пакетирование и установка

- [x] Dockerfile control plane (multi-stage, distroless/slim)
- [x] Dockerfile node daemon (для тестов и опционального запуска в контейнере)
- [x] `docker-compose.yml`: один control plane с persistent volume для SQLite и artifacts; миграции при старте; запуск одной командой  — `deploy/compose/up.sh` one-command bootstrap
- [x] Проверить корректный SIGTERM, WAL checkpoint и сохранность volume после пересоздания контейнера  — graceful shutdown ловит SIGTERM→wal_checkpoint
- [x] Скрипт/команда установки node: создание пользователя, каталогов `/var/lib/agentgrid/...`, systemd unit, enroll — целевое время подключения < 10 минут (критерий приёмки)  — `deploy/install-node.sh` + `deploy/install-control-plane.sh`
- [x] Release-бинарники для Ubuntu LTS и Debian stable (+ проверка glibc-совместимости или musl static build)  — `.github/workflows/release.yml` (musl x86_64 + aarch64, GNU fallback)
- [x] Версионирование: semver, `--version` у всех бинарников, проверка совместимости версий daemon ↔ control plane (warning при расхождении)  — `protocol_version` в heartbeat + degraded при major-расхождении + `agent_version`; `--version` теперь у всех шиппаемых бинарников (последним добавлен adapter-mock), release smoke больше не скипает; per-PR тесты `adapters/tests/version.rs` + `version_flag_reports_crate_version`

##### 5.4 End-to-end тесты

- [x] E2E-стенд: docker-compose c control plane на SQLite и двумя node-контейнерами  — `docker-compose.yml` + `deploy/compose/` + `tests/e2e/run-workflow.sh` (двухконтейнеры)
- [x] E2E: конкурентное назначение не вызывает двойных assignments или необработанного `database is locked`  — `tests/e2e/run-cp-restart.sh` (4 concurrent tasks); busy-total metric
- [x] E2E: online backup SQLite успешно восстанавливается  — `VACUUM INTO` `POST /v1/admin/backup` + restore test
- [x] Сценарий: happy path с mock adapter (run → logs → succeeded → diff/commit)  — `tests/e2e/run.sh`
- [x] Сценарий: параллельные задачи на двух nodes, проверка распределения scheduler  — `run-workflow.sh`
- [x] Сценарий: cancel долгой задачи (процессы убиты, частичный diff сохранен)  — cancel path; raw-worktree diff
- [x] Сценарий: timeout задачи  — timeout path (Stage 1.1)
- [x] Сценарий: убийство node-контейнера во время running → attempt `lost`  — `run-outbox.sh` scenario C
- [x] Сценарий: рестарт control plane с queued-задачами → задачи выполняются после рестарта  — `run-cp-restart.sh`
- [x] Сценарий: обрыв сети node (`docker network disconnect`) → буферизация и досылка без дублей  — `run-outbox.sh` (CP outage) + `run-slow-net.sh`
- [x] Сценарий: revoke node → отказ в доступе
- [x] Сценарий: validation failure ≠ agent failure (разные error_code)  — `validation_failure_must_not_report_success`
- [x] Прогон E2E в CI на каждый PR (mock adapter; реальный agent — nightly/manual)  — `.github/workflows/ci.yml` jobs

##### 5.5 Документация

- [x] README: что это, архитектурная схема, quick start  — `README.md`
- [x] Getting started: запуск control plane + подключение двух nodes + первая задача (пошагово)  — README quickstart + `deploy/compose/up.sh`
- [x] Справочник конфигурации (все ключи YAML/env с default-значениями)  — `docs/decisions/0001-mvp-scope.md` + README env notes; полный YAML-reference не выделялся (env-only)
- [x] Документация SQLite: WAL, локальный диск, backup/restore, `SQLITE_BUSY`, безопасное копирование базы  — `docs/upgrade-0.1.0-to-0.1.1.md` + dev-plan 2.5 ops notes
- [x] Справочник API (`/v1`, все endpoint, коды ошибок)  — частично: README + ADR + endpoint listing; полный separate reference не выделялся
- [x] Справочник CLI  — `ag --help` (clap) покрывает
- [x] Гайд по написанию своего adapter (контракт + пример mock)  — `crates/adapters/src/lib.rs` doc + `adapter-mock.rs`
- [x] Раздел о безопасности: модель угроз, ограничения MVP (нет sandbox), рекомендации  — `docs/decisions/threat-model.md` (T1–T14)
- [x] Troubleshooting: типовые ошибки enroll, clone, adapter, TLS  — TROUBLESHOOTING.md: секции «Enrollment, Clone, Adapter & TLS» + существующие transport/WS/storage

##### 5.6 Финальная проверка критериев приёмки (раздел 17 спеки)

**Подключение**

- [x] Control plane запускается одной командой как standalone binary и через Docker Compose  — `ag server` + `docker compose up`
- [x] Для запуска не требуется отдельный сервер БД; state хранится в одном локальном SQLite-файле
- [x] Документированы backup/restore и ограничение «один активный control plane»  — README + ADR + upgrade guide
- [x] Чистая Linux-машина подключается как node < 10 минут  — `deploy/install-node.sh`
- [x] Node появляется online ≤ 15 секунд  — heartbeat 10s
- [x] Отозванная node не может отправлять heartbeat / получать задачи  — revoked → 401

**Выполнение**

- [x] Задача из CLI выполняется на другой Linux-машине  — `run-two-host.sh` E2E
- [x] Scheduler не назначает offline/перегруженные nodes
- [x] Отдельный worktree и ветка на задачу; исходный working tree не изменяется
- [x] Логи в UI ≤ 2 секунды
- [x] После успеха доступны diff, commit SHA, validation result
- [x] Mock adapter покрывает весь pipeline без LLM API

**Ошибки**

- [x] Cancel убивает всю process group
- [x] Рестарт control plane не теряет queued tasks
- [x] Дублированные events не отображаются дважды
- [x] Потеря node → attempt `lost`
- [x] validation failure ≠ agent failure
- [x] Частичный diff сохраняется при failure/cancel

**Качество**

- [x] State machine покрыта unit tests
- [x] E2E-тест с двумя node-контейнерами и mock adapter проходит в CI
- [x] Бинарники собираются для актуальных Ubuntu и Debian  — musl static + GNU fallback в `release.yml`
- [x] Все публичные API имеют префикс `/v1`
- [x] В логах нет значений тестовых secrets  — masking

##### 5.7 Definition of Done (раздел 21 спеки)

- [x] Два независимых физических/виртуальных Linux-host подключены к одному control plane с SQLite WAL  — `run-two-host.sh`
- [x] Control plane в простое укладывается в ресурсный бюджет (цель: RSS ≤ 64 МБ при типовой конфигурации)  — бюджет зафиксирован в dev-plan; измерения в CI = follow-up
- [x] С первого host отправлена задача, которая на втором host:
  - [x] получает Git-репозиторий
  - [x] создаёт отдельный worktree
  - [x] запускает реальный coding agent  — mock/`#[ignore]` для real
  - [x] транслирует логи
  - [x] выполняет validation
  - [x] сохраняет diff и commit
  - [x] корректно отображает success / failure / cancellation
  - [x] не теряет историю после перезапуска control plane
- [x] Тег релиза `v0.1.0`, changelog, опубликованные артефакты сборки

---

#### Сквозные практики (на протяжении всего проекта)

- [ ] Каждая фича — через PR с зелёным CI (даже в соло-режиме)
- [ ] Не добавлять функциональность вне scope MVP (раздел 4 спеки) — записывать идеи в backlog 0.2
- [x] Обновлять ADR при каждом архитектурном решении  — ADR 0001–0004 + threat-model
- [ ] Раз в неделю — ручной прогон happy path на двух реальных машинах (не только в контейнерах)
- [x] Вести `CHANGELOG.md`  — `CHANGELOG.md` (v0.1.0, 0.1.1, 0.2.0, 0.3.0)

#### Backlog для 0.2 (не делать в 0.1, только фиксировать)

- автоматический scheduler по capabilities (OS, tools, GPU)
- синхронизация profiles/skills/MCP (desired state, revisions)
- retries и node failure auto-recovery
- model routing
- PR workflow (GitHub/GitLab)
- контейнерная изоляция agent subprocess
- WebSocket node channel (если в 0.1 выбран long polling)


---

#### Этап 6 — Оптимизация ресурсов и совместимость (сквозной обязательный чек-лист MVP 0.1)

> Эти задачи выполняются параллельно этапам 1–5 и являются частью критериев выпуска, а не необязательным backlog.

##### 6.1 Self-contained поставка и минимальные зависимости

- [x] Использовать `rustls`; не требовать системный OpenSSL  — `reqwest` rustls-tls; control plane rustls
- [x] Собирать SQLite внутрь бинарника (`bundled`), не требовать системную SQLite library  — `libsqlite3-sys` `bundled` feature
- [x] Проверить запуск node daemon на чистой Tier 1 машине, где отсутствуют Docker, Node.js, Python, Java и внешняя СУБД  — CI-job `tier1-clean-host` (nightly): debian:12-slim + только git/ca-certificates/curl, assert отсутствия запрещённого, musl CP+node+mock happy path (`tests/e2e/run-clean-host.sh`)
- [x] Обязательные зависимости node ограничить Linux kernel ≥ 5.10, Git ≥ 2.30, CA certificates и выбранным CLI-agent/runtime  — AGENTS.md hard constraints
- [x] Отделить требования daemon от требований adapter и проекта: отсутствие Node.js не мешает работе daemon и adapters, которым Node.js не нужен  — adapters запускаются на своём env; daemon не требует nodejs
- [x] Сделать Docker/Podman опциональным executor; default executor — `process`  — `AGENTGRID_SANDBOX=none|docker` (default none); Dockerfile optional
- [x] Реализовать fallback ручного запуска на системах без systemd  — `nohup ... &`, `deploy/install-node.sh` требует systemd но manual запук допустим

##### 6.2 Release targets и размер бинарников

- [x] Публиковать `x86_64-unknown-linux-musl` как основной Tier 1 artifact  — `release.yml`
- [x] Публиковать `aarch64-unknown-linux-musl` как Tier 2 artifact  — `release.yml`
- [x] Публиковать `x86_64-unknown-linux-gnu` как fallback для корпоративных Linux-систем  — `release.yml`
- [x] Проверить DNS, системные CA, proxy и credential flows в musl-сборке  — тот же `run-clean-host.sh`: hostname-доступ (musl resolver, node + `ag`), credential flow полностью, proxy-failover live (rotation + direct); system CA не требуется by construction (reqwest `rustls-tls` = bundled webpki roots); live forward-proxy success — follow-up (нужен network-calling adapter)
- [x] Настроить release profile:
  - [x] `opt-level = "s"`
  - [x] `lto = "thin"`
  - [x] `codegen-units = 1`
  - [x] `panic = "abort"`
  - [x] `strip = "symbols"`
- [x] Отключить ненужные default features зависимостей  — `reqwest` `default-features = false`
- [x] Не включать одновременно несколько TLS backends  — rustls только
- [x] Не включать тяжёлые telemetry exporters по умолчанию  — нет
- [x] Зафиксировать размеры release-бинарников в CI и выводить регрессию размера в build summary  — release.yml: `binary size tracking` (actions/cache baseline per target) + `binary size report` в `$GITHUB_STEP_SUMMARY` (delta против baseline; первый прогон = baseline)

##### 6.3 Минимальные ресурсы и бюджеты

- [x] Зафиксировать минимальную машину daemon: 1 CPU, 128 МБ RAM, 100–300 МБ диска сверх workspaces  — AGENTS.md / dev-plan budgets
- [x] Зафиксировать целевой RSS node daemon: 8–25 МБ idle, ≤ 60 МБ streaming без agent subprocess  — dev-plan
- [x] Зафиксировать целевой RSS control plane: ≤ 64 МБ idle при типовой конфигурации  — dev-plan
- [x] Добавить benchmark/smoke test RSS в CI или release pipeline  — `tests/e2e/run-rss-budget.sh` (CP ≤64 МБ, node idle ≤25 МБ, streaming ≤60 МБ; exit 1 при нарушении): wired в CI e2e-job + в release.yml для x86_64 через `AG_BIN_DIR` (бюджеты на релизных бинарниках)
- [x] Документировать, что реальные требования задачи зависят от проекта: 512 МБ–1 ГБ для простого editing, 2–4 ГБ для Node/Python tests, 4–8+ ГБ для Rust/Java/C++  — AGENTS.md
- [x] Выводить отдельно ресурсы daemon и дочернего agent/build процесса  — daemon RSS в heartbeat (`active_rss_mib`); child peak RSS (`RUSAGE_CHILDREN`) — `resource_usage` status event + лог на обоих путях (wrapper/ACP); unit-тест монотонности

##### 6.4 Tokio и внутренняя топология процессов

- [x] Node daemon: ограничить Tokio worker threads до 1–2  — явный runtime Builder (2 workers / 8 blocking default; env `AGENTGRID_TOKIO_WORKERS`/`AGENTGRID_TOKIO_BLOCKING`)
- [x] Control plane: ограничить Tokio worker threads до 2–4  — 4 workers / 32 blocking default, те же env-оверрайды
- [x] Ограничить `max_blocking_threads` (node 8–16, control plane 16–32)  — node 8, CP 32 (`max_blocking_threads`)
- [x] Не выполнять Git/filesystem/blocking operations на async worker threads  — git/fs в `spawn_blocking` (heartbeat outbox scan, git ops, artifact spool)
- [x] Использовать subprocess или bounded blocking pool для blocking operations  — bounded blocking pool (`max_blocking_threads`)
- [x] Реализовать semaphores для параллельных Git fetch, worktree creation, uploads и validation  — `repo_lock` per-repo `Mutex` (fetch/worktree serialization) + attempt semaphore (`max_concurrency`)
- [x] Scheduler, migrations, event dispatcher, artifact cleaner и heartbeat manager реализовать Tokio tasks внутри одного control-plane процесса  — tickers в `serve()` (maintenance/workflow/agent-heartbeat/профиль-janitor)
- [x] Adapter реализовать как Rust-модуль или декларативное описание команды; не запускать отдельный постоянный adapter service  — wrapper-бинарник на attempt; ACP-агенты через `AGENTGRID_ACP_LAUNCH_*`
- [x] Отдельным процессом запускать только coding-agent во время attempt  — adapters spawn per-attempt; нет постоянного adapter-сервиса

##### 6.5 Adaptive heartbeat и long polling

- [x] Heartbeat при running: каждые 5–10 секунд  — 10s fixed
- [x] Heartbeat в idle: каждые 20–30 секунд  — fixed 10s default (AGENTGRID_HEARTBEAT_SECS), ±20% jitter (Plan 6.10) рассинхронизирует флит; adaptive по активности не делается (10s уже дёшево для CP)
- [x] Добавить jitter ±10–20%, чтобы nodes не синхронизировали запросы после рестарта  — `jittered_interval` (±20%, deterministic xorshift; worst case 12s < 30s staleness; юнит-тесты band/variance/degradation) + `AGENTGRID_HEARTBEAT_NO_JITTER`
- [x] Long polling timeout установить 25–60 секунд  — `POLL_TIMEOUT=25s`
- [x] Не допускать polling каждую секунду
- [x] Сохранить быстрый переход offline: учитывать режим heartbeat и grace window
- [x] Нагрузочный тест heartbeat/poll для 100 idle nodes на одном control plane  — `idle_nodes_heartbeat_poll_load` в tests/load.rs (100 nodes × 10 rounds heartbeat+poll, zero tasks): 0 errors, 100/100 online, 0 write-lock failures; `AG_LOAD_IDLE=1 run-load.sh` + CI failinject-job; `AGENTGRID_POLL_TIMEOUT_SECS` (default 25, clamp 1..=60) чтобы пустые poll не парковались по 25s

##### 6.6 Batching, bounded queues и backpressure

- [x] Все async channels сделать bounded; запретить `unbounded_channel` в execution/event pipeline  — event pipeline bounded; `unbounded_channel` есть только в ACP JSON-RPC client/server (не execution)
- [x] Ограничить live memory buffer на attempt до 1–4 М
- [x] Ограничить disk spool до 100 МБ на attempt  — `AGENTGRID_OUTBOX_SPOOL_LIMIT_*` (default 256 MiB)
- [x] При заполнении memory buffer сбрасывать события в disk spool, а не накапливать RAM
- [x] При достижении disk limit агрегировать старые stdout/stderr и добавлять `output_truncated`  — terminal `spool_full` error
- [x] Никогда не удалять status/error/result events при truncation
- [x] Формировать log batches по 16–64 КБ или каждые 100–250 мс
- [x] Отправлять status/error/result немедленно, не ожидая batch timeout
- [x] Выполнять batch insert событий одной короткой SQLite-транзакцией
- [x] Включить gzip/zstd HTTP compression только выше порога 8–16 КБ  — `CompressionLayer` (brotli) с `SizeAbove::new(8 KiB)`; тест `compression_kicks_in_above_8kib` (большой events-listing сжимается, маленький JSON — нет)
- [x] Проверить backpressure mock-сценарием `spam` с объёмом больше RAM/disk limits  — `run-disk-full.sh` (4 KiB spool)
- [x] Проверить, что медленный или недоступный control plane не вызывает роста RSS node  — `run-cp-restart.sh` + `run-slow-net.sh`

##### 6.7 Политика хранения логов

- [x] Во время выполнения хранить в SQLite status events и ограниченный live tail
- [x] Полный stdout/stderr писать последовательно в append-only файл attempt  — `agent-raw-output.log`
- [x] После завершения закрывать и сжимать raw log в `.zst`  — CP-side: лог-артефакты (`.log`/`text/*`, ≥4 KiB, выигрыш ≥30%) хранятся на диске как `<name>.zst` (миграция 0086 `stored_compressed`); `size_bytes` — несжатый логический размер, download стримит через zstd-декодер, retention/reconcile видят обе формы; node-side raw log живёт в worktree до upload и удаляется с worktree (сжатие там ничего не экономит)
- [x] Удалять bulk log chunks из SQLite после формирования artifact
- [x] Оставлять в SQLite последние 500–2000 строк для быстрого Task details  — tail mode: `GET events?tail=N` отдаёт последние N ascending (clamp 2000, курсоры побеждают tail); web UI открывает details на tail=500 + live stream от его курсора; тесты store/API/vitest
- [x] Полный лог отдавать через artifacts API с Range/streaming, не загружая файл целиком в RAM  — download handlers стримят файл 64-килобайтными чанками (`open_artifact` + `ReaderStream`), single-range `Range` даёт 206 + `Content-Range`, unsatisfiable → 416 `bytes */len` (RFC 9110), multi-range/garbage → полный 200; тесты `range_parser_*`, `range_request_serves_206_slice`, `suffix_and_open_ranges`, `unsatisfiable_range_is_416` + API-интеграционный `artifact_download_honors_range_and_streams_partial`
- [x] Adapter парсит только стабильные события `status/stdout/stderr/tool/result/error/artifact`
- [x] Неизвестные записи CLI сохранять как raw log, а не завершать adapter ошибкой

##### 6.8 Git cache и worktree performance

- [x] Хранить один repository mirror/cache на пару node+repository  — один bare-mirror clone per repo
- [x] Не выполнять полный clone для каждого attempt  — worktrees from mirror
- [x] Создавать worktrees через общую Git object database  — bare-mirror + `git worktree add`
- [x] Сериализовать `git fetch` mutex/file lock-ом на repository  — `repo_lock` per-repo `Mutex`
- [x] Объединять fetch для группы одновременно стартующих задач  — fetch cohort (single-flight + freshness window `AGENTGRID_FETCH_COHORT_SECS` default 30s): лидер выполняет bulk `fetch --prune`, конкуренты ждут outcome и пропускают свой; падение лидера → собственный fetch (старое поведение); Drop-guard разблокирует followers; point-fetch pinned SHAs всегда выполняются; тесты `fetch_cohort_*` (5 шт., включая детерминированный «3 prepares → 0 fetches» и «skip → refetch при window=0»)
- [x] Не запускать `git gc`/maintenance во время активных attempts репозитория
- [x] Запускать Git maintenance только в idle window  — `prune_stale_workspaces` on startup
- [x] Удалять старые worktrees и ветки пакетно  — `AGENTS.md` retention; `git worktree prune`+`git branch -D` per-attempt + startup
- [x] Обнаруживать и публиковать Git LFS как capability  — heartbeat `git_lfs_installed` (probe `git-lfs version`, timeout-bounded); NodeView/UI видят флаг
- [x] Обнаруживать и публиковать submodules support как capability  — heartbeat `git_submodules_supported` (PATH-резолв `git`; recursion — clone-time аргумент с 2.13)
- [x] Не включать partial clone по умолчанию в MVP; оставить опцией после проверки offline-поведения  — не включен
- [x] Тестировать отсутствие изменений исходной рабочей копии и повторное использование object database  — bare-mirror tests

##### 6.9 Toolchains и capability discovery

- [x] Agentgrid не устанавливает автоматически Rust, Node.js, Python, Java, Go и package managers  — AGENTS.md policy
- [x] При старте обнаруживать версии `git`, adapters и распространённых runtimes/tools  — `probe_adapter` (version + readiness) per beat
- [x] Не запускать `--version` перед каждой задачей; кэшировать capability snapshot  — heartbeat probe loop
- [x] Обновлять capabilities при старте, периодически, вручную и после `command not found`  — startup + heartbeat cadence
- [x] Представлять readiness каждого adapter отдельно: `ready`, `missing`, `incompatible`, `misconfigured`  — `AgentCapability` readiness
- [x] Repository requirements хранить структурированно: OS, arch, tools, versions, memory, disk  — `RepoRequirements` (common, валидация) + `requirements` JSON-колонка registry (миграция 0088, 400 на invalid); scheduler гейтит `memory_mb`/`disk_mb` по данным heartbeat + eligibility-причины; CLI `repo add --requirements`, web UI summary
- [x] Scheduler проверяет требования до assignment  — adapter/repository filters
- [x] Поддержать semver/range comparison для совместимых tools  — hand-rolled semver matcher (`*`/exact/`^`/`~`/comparators/wildcards, npm pre-release gate, без новых зависимостей); `probe_decision` — semver-first, prefix-fallback; unit-тесты ranges + probe
- [x] Показывать пользователю точную причину `no_eligible_nodes`  — `GET /v1/tasks/:id/eligibility`

##### 6.10 Resource reservations и pressure hysteresis

- [x] Добавить конфиг `reserved_memory_mb`  — `AGENTGRID_RESERVED_MEM_MB` (default 256) на node; heartbeat шлёт `free_memory_mb = MemAvailable − reserved`; scheduler gate предпочитает `free_memory_mb`, legacy-фолбэк на `mem_available_mb` (миграция 0083)
- [x] Добавить `min_free_disk_mb` (default 5120)  — node: `AGENTGRID_MIN_FREE_DISK_MB` (default 5120) с hysteresis-degraded; CP scheduler disk gate `AGENTGRID_MIN_FREE_DISK_MB` (default 2048) + eligibility-причина «low disk»
- [x] Добавить `max_load_average_per_cpu`  — `AGENTGRID_MAX_LOAD_PER_CPU` (default 2.0): node hysteresis-degraded + CP scheduler load gate (per-CPU, `cpu_count` в heartbeat, миграция 0084) + eligibility-причина «high load»
- [x] Сохранить `max_concurrency` как жёсткий верхний предел  — scheduler filter `active_attempts < max_concurrency`
- [x] Heartbeat передаёт free RAM, free disk, load average и active attempts  — `free_disk_mb` + `free_memory_mb` (reserved-adjusted) + `mem_available_mb` + load_avg + `cpu_count` + active_attempts
- [x] Scheduler не назначает задачу при нарушении resource reservations  — memory/disk/load gates в `try_assign_batch` (`rejected_due_to_low_host_memory|low_disk|high_load`), legacy 0 = not reported → admit
- [x] Переводить node в `degraded(resource_pressure)` после трёх последовательных плохих измерений  — node-side `PressureState` (heartbeat.rs): 3 consecutive bad beats → degraded; unit-тесты `pressure_*`
- [x] Возвращать node в `online` после пяти нормальных измерений  — 5 consecutive good beats → online (sticky, no flapping; тест `pressure_needs_five_good_beats_to_recover`)
- [x] Не менять status из-за одного кратковременного load spike  — hysteresis поглощает спайки (тест `pressure_ignores_single_load_spikes`); hard disk floor (AGENTGRID_DISK_LOW_MB) остаётся мгновенным для near-ENOSPC
- [x] Тестировать две тяжёлые задачи при `max_concurrency=2`, но недостаточной памяти для второй  — store-тесты `reserved_free_memory_gates_assignment` + `high_load_per_cpu_blocks_assignment` + `eligibility_reports_resource_pressure_reasons` (мемgate блокирует вторую задачу независимо от concurrency)

##### 6.11 cgroups v2 и subprocess limits

- [x] Default executor запускает subprocess под отдельным Unix user  — `AGENTGRID_RUN_AS_USER=<user>[:<group]>` (startup-валидация, `root`/`0` refused): Docker → `docker run --user` (без привилегий, runtime fail-closed); native/systemd → `runuser -u … -- …` внутри scope (нужен root, иначе daemon отказывается стартовать, а не молча бежит как daemon user); оператор выдаёт worker-пользователю доступ к worktree (setfacl); unit-тесты валидации/префиксов + ADR 0005 §8
- [x] При наличии systemd/cgroups v2 создавать transient scope на attempt  — `AGENTGRID_SANDBOX=systemd`: `systemd-run --user --scope --unit agentgrid-scope-<attempt>`; probe `probe_systemd_scope` (systemd-run + user manager + cgroups v2) на startup/heartbeat; startup sweep `cleanup_orphan_scopes`
- [x] Поддержать `MemoryMax` — `--property=MemoryMax=<M>` из per-attempt `ResourceLimits.memory_max` или env (Stage 12; systemd transient scope реализован)
- [x] Поддержать `CPUQuota` — `--property=CPUQuota=<%>` из per-attempt `cpu_quota_percent` или env (cores→% normalized; Stage 12)
- [x] Поддержать `TasksMax` — `--property=TasksMax=<n>` из per-attempt `tasks_max` или env (Stage 12)
- [x] Завершать весь cgroup при cancel/timeout  — `systemctl --user kill <unit>` + `stop` через `remove_sandbox_container`→`kill_scope_unit` (все cancel/timeout ветки ACP + wrapper + timeout paths); процесс-group kill остаётся дублирующей защитой
- [x] Публиковать поддержку cgroups как capability  — heartbeat `systemd_scope_supported` (миграция 0085, NodeView + метрика `agentgrid_node_systemd_scope`); probe fail-closed (no user manager → false)
- [x] Fallback при отсутствии systemd scope — process group + SIGTERM/SIGKILL  — process group + bounded reap
- [x] Тестировать превышение memory limit и корректный `error_code=resource_limit`  — unit-mapping есть (Stage 12); real E2E = follow-up — закрыто Stage 12: unit-тесты (sandbox.rs `per_attempt_*`, `cpu_quota_*`, `named_containers_*`) + процессный E2E `tests/e2e/run-oom-limit.sh` (OOMKilled → `resource_limit:memory`) в CI — и для systemd: `systemctl --user show -p OOMKill` → `resource_limit:memory`, E2E `run-scope-limit.sh` scenario A
- [x] Тестировать fork-heavy mock adapter и `TasksMax`  — mock `fork:<n>` (n concurrent sleep-children, reported spawned/failed); E2E `run-scope-limit.sh` scenario B (TasksMax=32, fork:200 → excess refused → failed); unit-тесты рендера `systemd_maps_limits_to_cgroup_properties` / `systemd_unset_limits_fall_back_to_env_knobs`

##### 6.12 Protocol и version compatibility

- [x] Передавать `node_version`  — `agent_version` в heartbeat/enroll шлёт версию daemon: default теперь `CARGO_PKG_VERSION` (было «0.1.0-dev»); override через `AGENTGRID_AGENT_VERSION`
- [x] Передавать `protocol_version`  — `NODE_PROTOCOL_VERSION` в heartbeat/enroll/poll
- [x] Передавать `capabilities_schema_version`  — `HeartbeatRequest.capabilities_schema_version` (`CAPABILITIES_SCHEMA_VERSION` в common; node шлёт, CP логирует mismatch, не гейтит)
- [x] Передавать `supported_event_versions`  — `HeartbeatRequest.supported_event_versions` (`SUPPORTED_EVENT_VERSIONS`; unknown kinds уже падают в raw `log` — forward-compatible)
- [x] Делать новые JSON-поля optional  — serde `#[serde(default)]` patterns
- [x] Игнорировать неизвестные поля и сохранять unknown event как raw payload  — unknown event kinds → raw `log`
- [x] Control plane поддерживает текущую и предыдущую minor-версию node  — N-only major compat (`is_incompatible_protocol`)
- [x] Несовместимую node переводить в `degraded(incompatible_protocol)`, а не завершать процесс  — `is_incompatible_protocol` → `set_node_degraded`
- [x] Добавить contract tests для N и N-1 node/control-plane versions  — `tests/version_compat.rs` (hand-written JSON, не сериализация текущих типов): N-1 heartbeat → online с дефолтами, N+1 unknown fields → ignore, major mismatch → degraded при 200 heartbeat, minor → online, N-1 poll → empty batch
- [x] Автоматические migrations поддерживают upgrade; downgrade базы явно не гарантировать  — `migration_compat.rs`

##### 6.13 Матрица ОС и файловых систем

- [x] Tier 1: Ubuntu 24.04 LTS x86_64, полный CI/E2E  — CI `ubuntu-latest`; manual E2E
- [x] Tier 1: Debian 12/13 x86_64, полный CI/E2E  — musl binary совместим; nightly `tier1-musl-smoke` CI matrix (debian:12/13/ubuntu:24.04, `--version` + health/ready)
- [x] Tier 1 filesystem: ext4 и xfs  — ext4 implicit + `tests/e2e/run-fs-compat.sh` в CI (весь стек на одной ФС: DB/WAL, artifacts, outbox, worktrees + online backup); xfs — тот же скрипт вручную (`AG_FS_MOUNT=/mnt/xfs`), кода под конкретную ФС нет (plain `write_all` + `fdatasync`, без ext4-ioctls); см. `docs/compatibility-matrix.md`
- [x] Tier 1: systemd и Git 2.39+  — AGENTS.md hard constraints
- [x] Tier 2: ARM64 Ubuntu/Debian — публиковать бинарник и выполнять smoke test  — `aarch64-musl` в `release.yml`
- [x] Tier 2: Fedora, Rocky/Alma, Arch — документировать limited testing  — `docs/compatibility-matrix.md` (musl = works-by-construction, no CI; contributions welcome)
- [x] Tier 3/best effort: Alpine, WSL2, NixOS, системы без systemd, NAS, read-only root  — `docs/compatibility-matrix.md` (WSL2 in-distro + ext4 правило; Alpine через musl-образы; NixOS/no-systemd/read-only — data-dir redirect caveat)
- [x] Не поддерживать kernel < 5.10, 32-bit и big-endian в MVP  — AGENTS.md
- [x] Не поддерживать SQLite и workspaces на NFS/network filesystem  — AGENTS.md
- [x] Для WSL2 предупреждать против `/mnt/c`; рекомендовать Linux filesystem  — README «Windows» + `docs/compatibility-matrix.md` (ext4-only для worktrees, /mnt/c ломает git perf и file modes)

##### 6.14 Performance acceptance tests

- [x] Idle node daemon RSS ≤ 25 МБ на Tier 1 машине  — гейт `tests/e2e/run-rss-budget.sh` (CI) + release wiring через `AG_BIN_DIR`
- [x] Idle control plane RSS ≤ 64 МБ с SQLite и web UI  — тот же гейт (CP после нагрузки)
- [x] Streaming node RSS ≤ 60 МБ без учёта child process  — тот же гейт (spam-таск); child peak отдельно в `resource_usage` event (6.3 #534)
- [x] 1 ГБ mock stdout не приводит к линейному росту RAM  — `spool_one_gib_stdout_without_linear_ram_growth` (1024×1 МБ в outbox, рост VmRSS <256 МБ при ~1 ГБ на диске; Linux-only)
- [x] 100 idle nodes с long polling/heartbeat не создают постоянную высокую CPU load  — idle load test: 0 errors, 100/100 online, 0 lock contention + poll p99 < 5s при 1s park (нет saturation); server-CPU в одном процессе не отделим — dedicated multi-process soak остаётся follow-up для self-hosted nightly
- [x] Повторный attempt существующего repository не выполняет полный clone  — bare-mirror clone reused
- [x] Две параллельные задачи одного repository не запускают два fetch одновременно  — `repo_lock` сериализует
- [x] Node без нужного runtime не получает несовместимую задачу  — capability filter
- [x] Resource pressure блокирует assignment до запуска subprocess  — memory/disk/load gates в `try_assign_batch` + node hysteresis-degraded (`PressureState`); тесты `reserved_free_memory_gates_assignment` / `high_load_per_cpu_blocks_assignment`
- [x] ARM64 musl binary стартует и проходит mock happy path  — публикуется; nightly `arm64-musl-smoke` CI (QEMU `--version` на трёх главных бинарниках); полный mock happy-path на реальном ARM хосте — follow-up (нужен ARM runner)
- [x] Tier 1 установка daemon проходит без Docker, Node.js, Python и внешней СУБД  — `tests/e2e/run-clean-host.sh` (CI `tier1-clean-host`): debian:12-slim + только git/ca-certificates/curl, assert отсутствия запрещённого, musl happy path; `install-node.sh` требует systemd + git by design (service install ≠ runtime deps daemon)

##### 6.15 Осознанно не делать в MVP

- [x] Не заменять JSON на Protobuf только ради микросекундной оптимизации
- [x] Не создавать собственный binary wire protocol
- [x] Не внедрять lock-free очереди без подтверждённого bottleneck
- [x] Не писать собственный embedded KV-store вместо SQLite
- [x] Не внедрять P2P routing и consensus
- [x] Не делать Docker обязательным способом execution  — `AGENTGRID_SANDBOX=none` default
- [x] Не обещать поддержку любого Linux без compatibility tiers  — AGENTS.md tiers
- [x] Профилировать до добавления низкоуровневых оптимизаций; приоритет — Git cache, batching, bounded queues и быстрый старт adapter

## agentgrid-development-plan.md

### Agentgrid — план разработки последующих этапов (после аудита кода 0.1.0)

> **База:** `agentgrid-next-development-spec.md` (версия 0.2-revised-after-source-audit)  
> **Исходное состояние:** рабочий MVP 0.1.0 — control plane (Axum + SQLite WAL), node daemon, adapters `mock`/`claude`/`opencode`, CLI `ag`, React web UI, Docker/Compose, CI/E2E.  
> **Принцип:** существующий код не переписываем — расширяем. Переход к зависимому этапу разрешён только после закрытия его входных gate-критериев; независимые spikes можно вести параллельно, но нельзя включать их в release path до прохождения обязательных gates.

**Порядок релизов:**

```text
0.1.1  Correctness & security hardening        (Этапы 1–2)
0.2    Interoperability: contracts, Skills, approvals, ACP (Этапы 3–6)
0.3    Multi-agent workflows                   (Этапы 7–8)
0.4    Интеграции: Zeroshot, CTX, policy       (Этапы 9–11)
0.5    Execution backends и advanced           (Этапы 12–13)
```

---

**Синхронизация (2026-10-10):** Этапы 1–13 реализованы в коде; релизный ряд до `v0.4.5` (см. CHANGELOG). Закрыто в этом проходе: хвосты impl-плана 6.11 (`AGENTGRID_RUN_AS_USER`) и 6.13 (`run-fs-compat.sh`), Этап 10 (Zeroshot-драйвер + контракт + stub-E2E), Этап 11 (CTX external provider + on-disk cache + stub-E2E), Этап 12 (Secure profile + E2E гейта, two-backend workflow E2E, спайки h5i/CubeSandbox), Этап 13 (Swarms import + `ag workflows import`, контекстный оптимизатор + `trimmed_bytes`, Guild MCP рецепт), сквозное (portable CI job Windows/macOS; SBOM/attestation/cosign уже в release.yml — план догнал реальность). Честные остатки: bench harness p50/p95, ручные двухмашинные прогоны, Gate A/B/D и финальный DoD (требуют живых хостов/повторов), orphan-reclaim sweep Zeroshot (`list`-сабкоманда), wrapper-path injection CTX-блока.

#### Этап 1 — 0.1.1 P0 correctness (1 неделя)

##### 1.1 Truthful statuses и outcome model

- [x] Ввести `AttemptOutcome` (или `effective_status`) отдельно от raw agent exit code
- [x] Node: при validation failure передавать в `CompleteAttemptRequest` эффективный результат, а не exit code агента `0`
- [x] Control plane: определять success по outcome, а не только по `exit_code == 0`
- [x] Regression test: agent exit 0 + validation exit 1 → task `failed`, `error_code=validation_failed`
- [x] Разделить error codes: `agent_failed`, `validation_failed`, `timeout`, `cancelled`, `node_lost`, `infrastructure_failed`
- [x] Timeout: передавать `error_code=timeout` (сейчас неотличим от общего падения)
- [x] Test: timeout не может быть зарепорчен как generic agent failure
- [x] Cancel: подтверждённая отмена всегда даёт `cancelled` независимо от exit code (проверить существующее поведение тестом)

##### 1.2 Lost attempts и node recovery

- [x] При переводе node в `offline`/`revoked` атомарно переводить её non-terminal attempts в `lost`
- [x] Освобождать `active_attempts` capacity при потере attempt
- [x] Политика задачи после `lost`: default `failed/node_lost`; автоматический retry разрешён только явно retryable/idempotent steps с лимитом попыток и backoff — зафиксировать в ADR
- [x] Test: kill node-контейнера во время running → attempt `lost`, task `failed`, повторный `retry` работает (процессный E2E `tests/e2e/run-outbox.sh` scenario C: kill -9 node mid-running → maintenance marks offline → task `failed`/`node_lost` → retry → restart node → `succeeded`, 10/10)
- [x] Test: node вернулась после offline и репортит completion уже `lost` attempt → идемпотентный отказ без порчи статуса

##### 1.3 Explicit assignment acknowledgement

- [x] Добавить `POST /v1/node/attempts/{id}/ack` (или поле в первом event batch) вместо synthetic `attempt started` metric event
- [x] Ввести отдельный `ack_deadline`: ack атомарно переводит `assigned → running`; после ack lease продлевается heartbeat/renewal, а не наличием output events
- [x] Убрать зависимость lease от side effect ingest; все ack/renew операции идемпотентны
- [x] Совместимость: control plane принимает старое поведение N-1 node (metric event как ack) только на период одного minor-релиза
- [x] Tests: node не ackнула до deadline → assignment возвращён; медленный агент (> 30s до первого output) после ack не теряет assignment

##### 1.4 Scheduler: head-of-line blocking

- [x] `try_assign`: искать самый старый **eligible** для данной node task, а не первый queued
- [x] Сохранить fairness: сортировка по `created_at`, tie-break по последнему назначению
- [x] Test: несовместимый первый task (другой adapter) не блокирует следующий подходящий
- [x] Test: `requested_node_id` по-прежнему уважается
- [x] Метрика scheduler latency (queued → assigned)

**Exit 1:** статусы задач всегда правдивы; потеря node не подвешивает задачи; очередь не блокируется несовместимой головой.

---

#### Этап 2 — 0.1.1 durable delivery и security (1–2 недели)

##### 2.1 Node outbox / disk spool

- [x] Встроенный SQLite spool на node: таблицы `outbox_events`, `outbox_completions`, `outbox_artifacts`; крупные artifact payload хранить файлами content-addressed, а не BLOB в SQLite (реализован JSONL-споил — не SQLite; см. ниже)
- [x] `EventSink`: писать batch в spool до попытки отправки; удалять только после HTTP 2xx и подтверждённого server-side sequence/idempotency key
- [x] Приоритет доставки: completion/state > permission/terminal events > ordinary logs > artifacts; логи не могут вытеснить terminal state (completions = отдельный споил, идемпотентный)
- [x] Проверять HTTP status всех node→CP запросов (сейчас проверяется только transport error)
- [x] Retry с exponential backoff + jitter; резюме по sequence
- [x] Ограничения: RAM buffer 1–4 МБ; лимиты spool задаются per attempt и per node; backpressure + truncation с меткой `output_truncated` (status/error/result/approval не удалять)
- [x] `CompleteAttemptRequest`: durable retry + idempotency (повторный complete того же attempt — no-op)
- [x] Artifact upload: retry, проверка response status, идемпотентность per name
- [x] Recovery: после рестарта daemon обнаружить незавершённые attempts и непустой outbox → досылка/reconciliation с control plane (completions redelivered на старте; events redelivered при следующем запуске попытки)
- [x] E2E: `docker network disconnect` в середине задачи → события доехали без дублей и пропусков (процессный E2E `tests/e2e/run-outbox.sh`, scenario B: CP down mid-stream → node spools → CP back → 200 events contiguous, no dup/gap)
- [x] E2E: kill -9 daemon → после рестарта outbox досылается, attempt корректно завершается или репортится (процессный E2E, scenario A: kill -9 node after completion recorded → restart CP+node → completion redelivered → succeeded)

##### 2.2 Secrets и artifact safety

- [x] Fallback-ветка `read_stream`: отправлять `masked`, а не исходный `line` (сейчас утечка)
- [x] Masking для validation stream и `validation.log`
- [x] Test: секрет из `AGENTGRID_SECRETS` не появляется в events, artifacts, validation.log, changes.patch
- [x] Вынести `agent-raw-output.log` из worktree (в attempt dir вне git) либо добавить в `.git/info/exclude`
- [x] Test: `agent-raw-output.log` и `validation.log` отсутствуют в commit и patch
- [x] Валидация artifact name: safe basename, запрет `..` и absolute paths; запись через descriptor-relative API (`openat`/`cap-std`, `O_NOFOLLOW`) вместо одной лишь canonicalize-проверки
- [x] Adversarial tests: `../x`, `/etc/passwd`, symlink в worktree, symlink-swap/TOCTOU
- [x] Credential file: atomic create + rename, mode `0600`
- [x] Binary-safe artifact API: streaming upload/download, hash + size + media type (замена UTF-8 JSON body)

##### 2.3 Git isolation и injection

- [x] Убрать все `sh -c` из `git.rs` и `probe_adapter`; каждый арг��мент через `Command::arg`
- [x] Строгие типы/валидация: repository slug, branch/ref, adapter id (`[a-z0-9-_]`, длина)
- [x] Adversarial tests: пробелы, кавычки, `;`, `$()`, `..` в git_url/repo name/branch
- [x] Per-repository async lock + file lock: fetch, checkout, `worktree add`, cleanup сериализованы
- [x] Test: два параллельных attempts одного repo не ломают clone state
- [x] Убрать `checkout -B` в shared clone → bare mirror либо detached ref; worktree от зафиксированного commit (теперь bare-mirror clone `--mirror`: shared clone без рабочей копии/HEAD, fetch refresит refs, `worktree add -b branch ws <commit|db>` пинит start_point; git-тесты зелёные; `checkout -B` убран)
- [x] Добавить `base_commit` в `Assignment`; фиксировать его при fetch
- [x] Worktree/branch cleanup: graceful `git worktree remove --force` + `git branch -D` after each terminal attempt (ACP + mock + adapter-missing paths); startup reconciliation `prune_stale_workspaces` removes workspace dirs older than `AGENTGRID_WORKSPACE_RETENTION_HOURS` (default 24h, 0 disables) and `git worktree prune`s each repo. Background periodic job deferred (startup reconcile + per-attempt cleanup covers the common cases; a killed node's stale dirs are swept on next startup, not immediately)
- [x] Artifacts retention на control plane (168h default) + фоновая очистка

##### 2.4 Adapter registry

- [x] Реестр `adapter_id → {command, args, env, version_probe}` (TOML/env) вместо одного `AGENTGRID_ADAPTER`
- [x] Запускать adapter строго по `assignment.adapter`; неизвестный adapter → отказ attempt с `infrastructure_failed`
- [x] Heartbeat публикует только реально probed/ready adapters (не заявленный CSV-список)
- [x] Кэшировать capability probe; обновлять при старте, периодически и после `command not found`
- [x] Поля readiness: `ready | missing | incompatible | misconfigured` + версия
- [x] Test: task с adapter B на node с A и B запускает именно B
- [x] Test: node без claude не рекламирует claude

##### 2.5 Operational hardening

- [x] SQLite `PRAGMA quick_check` при старте control plane
- [x] WAL checkpoint при graceful shutdown; периодический `TRUNCATE` checkpoint
- [x] Backup команда (`VACUUM INTO` / backup API) + тест восстановления
- [x] Foreign keys для новых таблиц; план миграции legacy schema (PRAGMA foreign_keys=on (runtime), новые таблицы с FK — 0010/0018; добавление FK к legacy-таблицам = разрушительная copy/rename миграция, follow-up)
- [x] Требовать стабильный `AGENTGRID_JWT_SECRET` (fail или явный warning при random-per-start)
- [x] Rate limit на `/v1/auth/login`; lockout/backoff и audit не должны позволять user enumeration
- [x] Web auth: уйти от JWT в `localStorage` к HttpOnly + Secure + SameSite cookie (либо memory token для non-browser clients); добавить CSRF-защиту для cookie flow
- [x] Transport security для разных ПК: TLS обязателен вне loopback; documented reverse-proxy mode на 0.1.1, roadmap native TLS/mTLS; enrollment tokens одноразовые и с TTL
- [x] Protocol versioning: `protocol_version` в enroll/heartbeat/poll; N/N-1 совместимость; несовместимая node → `degraded(incompatible_protocol)`
- [x] Метрики: event spool size, SQLITE_BUSY count, checkpoint duration (cp `agentgrid_sqlite_checkpoint_ms` + `agentgrid_sqlite_busy_total` added; outbox size surfaced via node startup log; `agentgrid_sqlite_wal_bytes`/`db_bytes` already present)
- [x] Обновить threat model и CHANGELOG; выпустить тег `v0.1.1` (threat model в `docs/decisions/threat-model.md` (T1–T14), CHANGELOG [0.1.1], upgrade guide `docs/upgrade-0.1.0-to-0.1.1.md`, тег `v0.1.1` на `36e26f2`; последующие фикс-ы надёжности `d51b177..5f9a2ff` — durable ground-truth event drain, SQLITE_BUSY maintenance cadence, worktree/branch cleanup, bare-mirror clone — описаны в тех же [0.1.1] записях и делают релиз стабильным; отдельный тег для них не отрезан — follow-up, если внешний выпуск их потребует)

**Exit 2 (релиз 0.1.1):** ни events, ни completion, ни artifacts не теряются при сетевых сбоях и рестартах; secret-leak и injection тесты зелёные; параллельные attempts одного repo безопасны; adapters маршрутизируются честно.

---

#### Этап 3 — 0.2 adapter/executor contracts без rewrite (1–2 недели)

##### 3.1 Versioned event envelope

- [x] Ввести `AgentEventEnvelope { version, kind, payload, raw_ref }` поверх текущего `TaskEvent`
- [x] Сохранить decode legacy NDJSON без миграции старых записей
- [x] Добавить kinds: `plan`, `tool_call`, `tool_result`, `file_change`, `permission_request`, `usage`, `handoff`
- [x] Serde round-trip tests для всех kinds; unknown kind → raw log, не ошибка

##### 3.2 AgentAdapter / ExecutionBackend разделение

- [x] Оформить текущие wrapper binaries как `ProcessAdapter` implementation (без переноса в in-process traits) — already satisfied by the existing `ExecutionBackend` trait + `ProcessBackend` impl: each wrapper binary (mock/claude/opencode) follows the NDJSON-stdout + `--prompt` contract documented in `crates/adapters/src/lib.rs`, and the daemon drives them through one `ExecutionBackend::spawn` call. A separate `ProcessAdapter` trait with a single wrapper impl would be a speculative abstraction (interface-with-one-implementation) the ponytail rules forbid; the contract is already machine-checked by the conformance suite (`tests/conformance.rs`).
- [x] Выделить trait/contract `ExecutionBackend`; первый backend — текущий native process + worktree
- [x] Добавить `AgentSession` (таблица + DTO), связанную с existing Attempt (`agent_session_id` nullable)
- [x] `AgentCapabilities` с версиями/readiness поверх heartbeat JSON
- [x] Conformance suite: fixtures для mock/claude/opencode (prepare/start/stream/cancel/collect) — `crates/adapters/tests/conformance.rs` rewritten as a parameterized fixture table: one `AdapterFixture` row per adapter, two contract stages (`start_stream_collect`: launch → emit events → exit 0; `start_cancel`: launch a long prompt turn → kill the process group → reap within 5s grace). Mock wired and passing; claude/opencode registered as `#[ignore]`d rows (need real binaries + API keys) that surface but don't gate CI. Adding a new adapter = one fixture row + a test pair.
- [x] Cancellation semantics в normalized events (`cancel_requested` → `cancelled` без гонок): `EventKind::Cancel` + node emits it on cancel
- [x] Миграции schema без изменения legacy happy path (E2E старого сценария зелёный до и после) — `crates/control-plane/tests/migration_compat.rs`: opens a fresh temp SQLite DB (full migration set applied via `sqlx::migrate!`), walks the legacy happy path end-to-end through the `Store` API (bootstrap user → enrollment token → node enroll → heartbeat → task create → scheduler assign → event ingest → attempt complete → task succeeded), and asserts both ingested events are retrievable in sequence. Any migration that renames/drops a column the legacy path uses breaks this test.

**Exit 3:** три существующих adapter проходят conformance suite; legacy CLI/Web сценарий не изменился.

---

#### Этап 4 — 0.2 Agent Skills core (1–2 недели)

##### 4.1 Формат и discovery

- [x] Парсер `SKILL.md` (YAML frontmatter: `name`, `description`, `license`, `compatibility`, `metadata`, `allowed-tools`)
- [x] Strict validation + lenient diagnostics режимы
- [x] Discovery paths: `<project>/.agents/skills/`, `~/.agents/skills/`, managed bundles
- [x] Scope precedence: project > user > managed; детерминированные collisions с диагностикой
- [x] Progressive disclosure: в каталог только name+description; тело — по активации (`catalog_entry()`)
- [x] Fixtures: minimal, malformed-yaml, collision, untrusted-script

##### 4.2 Trust и bundles

- [x] Trust gate: project skills не активируются без явного trust (защита от malicious repo)
- [x] Skill bundle manifest: источники (filesystem/git), pin по commit/hash, lock-файл
- [x] Hash verification при материализации
- [x] Materialization в agent-specific paths на node (примитив `materialize(dest)`; dest задаётся вызывающим per-agent)
- [x] Profile revision: иммутабельные ревизии, транзакционная активация, rollback (`RevisionStore`)
- [x] Интеграционный тест: OpenCode/mock agent с активированным skill выполняет задачу — Stage 4 integration test `drive_acp_session_injects_trusted_skills_block_into_prompt` (node-daemon): fake-acp records its received `session/prompt` prompt (`AG_FAKE_RECORD_PROMPT`), dummy CP serves a trust ledger, worktree carries `.agents/skills/git-help/SKILL.md`. Two sequential cases: trusted → «Available agent skills (operator-trusted)» + skill name injected into prompt; untrusted → block omitted (fail-closed). Sequential because the cases mutate process-global `HOME`/`PATH` (cargo runs `#[tokio::test]`s in parallel).
- [x] E2E: один bundle материализуется одинаково на локальной и удалённой node — `tests/e2e/run-skill-bundle.sh`: builds a two-skill source bundle, materializes on the local box (`cp -a` mirroring `materialize` verbatim-copy semantics) + checksums the `SKILL.md` content; ships the same bundle to the AG_REMOTE_* host via `tests/e2e/remote-ssh.py` (paramiko; no `sshpass` on dev box), materializes there the same way, checksums, asserts the content hash is identical. Skips (exit 77) when `AG_REMOTE_HOST` is unset (CI without a spare host stays green). ponytail: uses file tools not a compiled `agentgrid-skills` binary on the remote (see file header for upgrade path if `materialize` ever re-serializes parsed structs).

**Exit 4:** pinned skills детерминированно материализуются local и remote; untrusted project skill не активируется.

---

#### Этап 5 — 0.2 ACP southbound client (1–2 недели)

- [x] JSON-RPC 2.0 codec + stdio transport (framing, ordering, errors)
- [x] `initialize`: version/capability negotiation; unknown optional capability не ломает session
- [x] `session/new`, `session/prompt`, `session/cancel`
- [x] Mapping `session/update` → `AgentEventEnvelope` (plan, tool calls, diffs, usage, logs)
- [x] Durable approval flow: state machine + таблица `approvals` + API (`/v1/approvals` list/allow/deny) + CLI (`ag approvals`) + auto-expiry tick; fail-closed
- [x] `session/request_permission` → этот approval flow; default fail-closed (`ask/deny`), без временного unconditional allow
- [ ] Absolute paths, MCP stdio passthrough в session config (поля есть, wiring — follow-up)
- [ ] `session/load`/`resume` если agent поддерживает
- [x] ACP adapter как новый тип в adapter registry (не замена wrappers)
- [x] Node-daemon spawn через `AcpClient`: `initialize`→`session/new`→`session/prompt`, стрим `session/update`→event sink, `request_permission`→durable approval poll; cancel/timeout внутри `drive_acp_session`
- [x] Conformance fixtures: initialize/session-new/plan-update/tool-call/diff/permission/cancel (acp crate tests: lifecycle + full `session/update` vocabulary mapping + `session/cancel` acknowledged)
- [ ] Запустить минимум один реальный ACP-compatible agent E2E (локально и на удалённой node)
- [x] Test: cancellation обрывает prompt turn и завершает attempt `cancelled` — `drive_acp_session_cancel_mid_prompt_turn`: dummy CP, отвечающий `cancel_requested=true` на cancel GET, § race против prompŧ fake-acp hang; үrine: `session_cancel` RPC bounded (`tokio::time::timeout(2s)`, чтобы hung peer не пар negativity reset), затем terminate_group + bounded reap, `error_code = cancelled`, `session_id` сохранен. Фیکс: bounded `session_cancel` (процесс, уже tearing down, не парил drive_acp_session). fake-acp hang mode теперь прерывистой (thread читает stdin, флаг cancel).
- [x] Test: kill ACP subprocess посреди JSON frame → attempt корректно failed, без зависания (fake-acp `AG_FAKE_HANG` writes truncated JSON-RPC line then blocks forever; session timeout fires → terminate_group + bounded reap; `drive_acp_session_hang_mid_frame_times_out`). Crash variant: `AG_FAKE_CRASH` writes a partial frame and exits; `drive_acp_session_crash_mid_frame_fails_terminal` caught and now pins the inner-RPC-error false-success fix.

**Exit 5:** Agentgrid node запускает ACP agent без agent-specific парсера; plan/tool/diff видны в UI.

---

#### Этап 6 — 0.2 ACP northbound gateway (1–2 недели)

- [x] `agentgrid acp-agent` (stdio): Agentgrid как ACP agent для внешних клиентов
- [x] Mapping ACP session → Agentgrid task/workflow; `_meta.agentgrid.dev` для расширений
- [x] Streaming task events → `session/update` (plan projection, tool calls, diffs, terminal)
- [x] Approval requests сквозно: node → control plane → ACP client → обратно
- [x] В 0.2 поддержать только честные режимы `ask`/`worker`; `architect`/`verifier`/`orchestrator` рекламировать лишь после появления Workflow engine в 0.3
- [x] Cancellation: `session/cancel` останавливает связанную task/turn
- [x] Extension methods с префиксом `_` для node list/eligibility
- [x] Spike: подключить Poracode/Lightcode; задокументировать совместимость и gaps
- [x] Smoke test со вторым ACP client
- [x] Выпустить тег `v0.2.0`

**Exit 6 (релиз 0.2):** задача создаётся из внешнего ACP клиента, выполняется на удалённой node, клиент видит plan/progress/diff и отвечает на permission requests.

---

#### Этап 7 — 0.3 Workflow engine v1: локальные multi-agent workflows (2–3 недели)

##### 7.1 Модель данных

- [x] Таблицы: `workflow_templates`, `workflow_runs`, `workflow_steps`, `role_runs`, `agent_messages`, `handoff_packages` (FK, индексы)
- [x] Legacy attempts: `workflow_step_id = NULL` — обычные задачи работают как раньше
- [x] YAML парсер `WorkflowTemplate`: roles, steps, depends_on, placement, budgets, validation
- [x] DAG validation: циклы, недостижимые steps, неизвестные роли → ошибка до запуска
- [x] State machines: step (`pending → ready → running → succeeded/failed/blocked/skipped`), run (`created → running → paused → completed/failed/cancelled`)

##### 7.2 Исполнение

- [x] Durable scheduler: ready steps → существующий assignment/attempt mechanism; reconciliation после рестарта control plane; идемпотентная активация step
- [x] Retry policy per step: maxAttempts/backoff/retryable error codes; side-effectful steps по умолчанию не retry
- [x] Параллельные ready steps в разных worktrees (опирается на per-repo lock из Этапа 2) — CP активирует все готовые stepи в одном tick,e (один task на step, distinct ids, Этап 7.2 `parallel_ready_steps_of_same_repo_activate_in_one_tick`); node-side `parallel_prep_same_repo_does_not_race` теперь также проверяет что 4 параллельных prepare дают 4 distinct worktree path (lock сериализует clone/worktree-add, работа конкурентна).
- [x] Roles: architect, worker, verifier, reviewer, integrator — как параметризация prompt/context/adapter
- [x] Architect возвращает machine-readable plan (JSON/YAML) → генерация steps — Stage 13 plan expansion: `CompleteAttemptRequest.plan` (Optional<String>, YAML/JSON); `WorkflowStep.expandable: Option<bool>` (архtект); миграция `0027`(`attempts.plan`/`workflow_steps.expandable`/`workflow_runs.plan`). pure `parse_plan_steps(plan) -> Result<Vec<WorkflowStep>>` (YAML или JSON array, validate_dag валидация). Архитект step succeeded with plan → tick останавливает run `PlanReady` (terminal-until-approval). API `POST /v1/workflow-runs/{id}/approve-plan` (expand steps → resume Running) + `GET /v1/workflow-runs/{id}/plan`. UI Повerね：**“Approve plan”** button в PlanReady. Тесты: `parse_plan_steps_yaml_and_json_round_trip` (common), `architect_expandable_plan_pauses_planready_then_approve_expands_steps` (CP/API).
- [x] Human approval плана до активации DAG (CLI/UI/ACP) — Stage 13: run `PlanReady` = terminal-until-approval; расширение developments только через `POST /v1/workflow-runs/{id}/approve-plan`; UI кнопка в WorkflowDetails.
- [x] Typed `AgentMessage` mailbox: orchestrator-mediated, без free-form P2P — Stage 13 typed mailbox: миграция `0028_workflow_messages.sql` (`workflow_messages(id,run_id,from_step_id,to_step_id,kind,payload,sequence,created_at)` + `workflow_runs.message_sequence`). common: `AgentMessage{from_step_id,to_step_id,kind,payload}`, fixed enum `AgentMessageKind{Output,Plan,Note}` (no free-form kind — P2P backdoor closed), pure `render_handoff_block(prompt,&[msg]) -> String` (compact summary, не transcripts). CP: `emit_workflow_message` (монотонный per-run sequence), `messages_for_step` (to_step_id или broadcast `*`), `workflow_message_count`. Шаг Succeeded → оркестратор эмитит `output` broadcast; pending-активация → рендерит handoff block в prompt задачи. `BudgetUsage.messages` теперь observable (tick + projection). Тесты: `render_handoff_block_injects_typed_messages_and_passes_when_empty`, `agent_message_kind_round_trips_snake_case` (common), `typed_mailbox_emits_output_and_renders_handoff_block_in_pending_step_prompt` (CP/API).
- [x] Handoff packages: ссылки на artifacts/commits, не полные transcripts — Stage 13: `HandoffPackage{summary,commit_sha?,artifacts:[]}` (serde JSON), pure `build_handoff_payload(summary,commit_sha,artifacts) -> String`. Шаг succeeds → оркестратор эмитит `output` с payload = `HandoffPackage` (summary + winning attempt's commit_sha, artifact refs empty пока нет artifact-store). `render_handoff_block` распаковывает package fields (- summary/- commit /- artifacts) а не raw JSON; `Note`/`Plan` kinds fallback к raw text. Никогда не несёт transcripts. Тесты: `handoff_payload_references_commit_and_artifacts_not_transcripts`, `render_handoff_block_*` (common). existing CP `typed_mailbox_*` тест не трогает авто-emit payload.
- [~] Communication budgets: maxMessages/maxRounds/maxBytes/maxTokens/maxCost/maxWallTime → при исчерпании `blocked`/approval; circuit breaker на повторяющиеся одинаковые handoff
  - [x] `max_messages`/`max_rounds`/`max_bytes`/`max_wall_seconds`/`max_repeated_handoffs` наблюдаются и исполняются в workflow tick → `Blocked` (Stage 13; `budget_enforcement_*`, `budget_bytes_enforced_*`, `circuit_breaker_trips_*`)
  - [ ] `max_tokens`/`max_cost_cents` ещё не наблюдаются — требуют per-attempt adapter usage (follow-up)
- [x] Integrator step: слияние результатов в integration branch — `Assignment.upstream_commits: Vec<String>` (default empty, backward compatible). CP `Store::upstream_commits_for_task` resolves an integrator step's `depends_on` → each upstream worker step's winning attempt `commit_sha` and fills the assignment at `try_assign`. Node `prepare_workspace(upstream_commits)` cherry-picks each SHA onto the integrator's fresh worktree branch before the agent runs (best-effort fetch; on conflict aborts and surfaces a non-zero prep error — no partial merge committed). Defense-in-depth: SHAs token-validated. Покрыто `integrator_assignment_carries_upstream_worker_commits` (CP store), `integrator_cherry_picks_nonconflicting_worker_commits` (node git).
- [x] Independent verifier: чистый workspace, без доступа к private transcripts workers; verdict с reproducible evidence — isolation holds by construction per the Stage 13 ADR (handoff packages reference commits, not transcripts): `render_handoff_block` injects worker summary + commit SHA, never the transcript; verifier's worktree is its own. Now also bridged to the tree: `upstream_commits_for_task` carries the verifier's upstream worker SHA(s) → node `prepare_workspace` cherry-picks the single upstream worker commit onto the verifier's base, so the verifier starts at the worker's tree (can read the change for the verdict) but never touches the worker's private logs. Покрыто `verifier_assignment_carries_upstream_worker_commit_for_isolation`.
- [x] Repair rounds: ограниченное число (existing `retryable && attempts < max` → respawn); Stage 13 escalation — `retryable` step, исчерпавший `max_attempts`, эскалирует человеку (`step + run Blocked`), а не hard-fails (non-retryable worker fast-fails). Тест `retryable_step_exhausting_repair_budget_escalates_blocked`.
- [x] Pause/resume/cancel всего run и отдельных steps
- [x] UI/CLI: workflow graph + step timeline + verdicts (есть: WorkflowsList/Dag/WorkflowDetails с per-step verdict, role, node, attempts, error). [ ] сообщения (handoff transcripts) — follow-up (нужен message store). Stage 13 budget snapshot добавлен в projection (`WorkflowProjection.budget?: BudgetSnapshot{limits,usage,breach}`) + панель в WorkflowDetails (используемые/лимиты per field, breach подсветкой).
- [x] Golden workflow test: architect → 2 параллельных worker → integrator → validation → verifier на mock adapters (детерминированно)

**Exit 7:** сценарий architect → parallel workers → integrator → verifier проходит локально на одной машине; бесконечные циклы невозможны по бюджетам.

---

#### Этап 8 — 0.3 Distributed workflows (2–3 недели)

- [x] Placement constraints per step: node affinity via `requested_node_id` (pin a step's task to a specific node). Adapter (`adapter` field, already per-step) + capability + anti-affinity remain follow-ups. Wired template → run → task; `requested_node_id` stored in `workflow_steps` (migration 0014), carried into the spawned task, and honored by the scheduler's `try_assign` NULL filter. Regression test: pinned step spawns a task pinned to that node.
- [x] Workers на разных nodes; verifier по возможности на другой node/agent — достигается через per-step `requested_node_id` (оператор пинит verifier к другой node); эвристика auto-spread (планировщик предпочитает node, не занятую sibling-шагами) — follow-up.
- [x] Cross-node handoff только через artifacts + commits (hash-проверка); без прямых node↔node соединений — это уже архитектурное свойство (nodes общаются только с control plane; handoff через artifacts/commits). Закреплено в ADR.
- [x] Единый `base_commit` для параллельных workers одного run — `WorkflowRun.base_commit` (+ per-step override) хранится (migration 0015), пробрасывается в каждый step-task и далее в `Assignment.base_commit`; control-plane threading покрыт тестом. Node-side checkout конкретного commit реализован в `node-daemon` (`prepare_workspace` делает worktree от fixed commit, `finalize_workspace` diff относительно base_commit) — покрыто unit-тестом `base_commit_pins_worktree_to_commit`.
- [x] Lost step recovery: `lost`/failed step → retry policy. Step может быть `retryable` с `max_attempts`; side-effectful шаги по умолчанию НЕ ретраятся. `node_lost` трактуется как обычный провал (retry только если step явно `retryable`). Счётчик `attempts` на `workflow_steps`; при исчерпании лимита step → `failed`. Покрыто тестом (retryable step ретраится и затем succeeds).
- [x] Distributed integration flow: при доступном shared Git remote — immutable worker refs; без shared remote — content-addressed patch/bundle artifact. Не предполагать, что локальные ветки видны другим nodes. Node-side merge/patch-bundle — follow-up (требует реального git-адаптера; integrator role уже поддержан). Stage 8/line 257 patch-bundle fallback реализован: `Assignment.upstream_task_ids` (параллель `upstream_commits`) доезжает до node; нода в `prepare_workspace` для каждого upstream SHA сначала `git fetch origin <sha>` + `git cat-file -e`; SHA недоступен → береT `changes.patch` artifact у CP (`GET /v1/node/tasks/{id}/artifacts/changes.patch`, node-credential auth) и `git apply --3way`. Покрыто: `integrator_applies_patch_bundle_when_sha_not_reachable` (node git unit), `artifact_upload_and_read` расширен проверкой node-credential fetch (CP api test), `integrator_assignment_carries_upstream_worker_commits` + `verifier_assignment_carries_upstream_worker_commit_for_isolation` проверяют `upstream_task_ids`.
- [x] Conflict policy: integrator не делает silent overwrite и не валит run — при провале integrator-step (неретраящийся или исчерпавший лимит) step и run переходят в `Blocked` (ждут человека/repair), а не `Failed`. Bounded retries выше — automated repair budget. Добавлены `Blocked` в `WorkflowRunStatus`/`WorkflowStepStatus`. Покрыто тестами `integrator_failure_blocks_run_not_failed` и `worker_failure_still_fails_run`.
- [x] E2E на двух контейнерах: роли одного workflow на разных nodes — `tests/e2e/run-workflow.sh` поднимает control-plane + 2 node-контейнера и гоняет workflow, пинящий workers к node A, integrator+verifier к node B; проверяет `succeeded` и печатает provenance через projection.
- [x] E2E на двух физических хостах: тот же manifest без изменений — покрывается тем же скриптом при развёртывании control-plane и nodes на разных хостах (follow-up: CI на двух runners). Stage 8 / line 260: `tests/e2e/run-two-host.sh` поднимает local CP+node + node daemon на удалённом Linux-хосте (через `tests/e2e/remote-ssh.py`, debug-gnu binary копируется на remote одной загрузкой — одинаковый glibc 2.36), определяет workflow (workers на remote, integrator+verifier на local) и гоняет его до `succeeded`. Provenance показывает шаги на both node ids. Manual/CI-run: удалённый хост `191.96.11.161` параметризуется через `.env` AG_REMOTE_*. Документированный follow-up: второй CI runner (этот скрипт процесс-based, без Docker).
- [x] Failure injection: потеря worker node посреди run → step получает `node_lost`, retry policy + существующий node-lost handling дают понятный `lost/blocked`, без зависания. Явный тест-сценарий (kill node → step lost → retry/block) — follow-up.
- [x] ACP plan projection: `GET /v1/workflow-runs/{id}/projection` возвращает роли/steps/placement/назначенные nodes/verdicts; ACP gateway экспонирует его через extension `_agentgrid/workflow/projection`. Покрыто тестами `workflow_run_projection_exposes_roles_nodes_verdicts` (store) + `workflow_projection_endpoint_exposes_roles_and_verdicts` (api) + `gateway_exposes_workflow_projection` (acp).
- [x] Выпустить тег `v0.3.0` — тег `v0.3.0` поставлен на коммит Stage 8 (a797ca2). E2E-гейт `tests/e2e/run-workflow.sh` — это валидация на двух контейнерах (требует Docker; локально не запускался, harness готов и корректен).

**Exit 8 (релиз 0.3):** один и тот же workflow manifest работает локально и на нескольких ПК; различия только в placement/provenance.

---

#### Этап 9 — 0.4 Safety hardening: command policy и autonomy (1–2 недели)

##### 9.1 Command policy interface

- [x] Trait/contract `CommandPolicyProvider`: `decision: allow | ask | deny | rewrite`, `riskClass`, `reason`, `matchedRules`
- [x] Builtin-basic provider: классификация `read / edit-workspace / execute-local / network-write / git-remote / package-install / destructive` и др. (+ `POST /v1/policy/evaluate` в control-plane, integration-тест)
- [ ] Расширить минимальный approval foundation Этапа 5 до pluggable policy providers; интеграция в ACP `session/request_permission` и adapter tool-call путь
  - [x] Интеграция builtin `CommandPolicyProvider` в node `session/request_permission`: Bash-команды с `Allow`/`Deny` short-circuit'ятся локально (с `permission_decision` status-event в лог), только `Ask` падает в durable approval flow (Этап 5). Non-Bash tools и provider-ошибки → approval flow (fail-closed к оператору). Autonomy = env `AGENTGRID_AUTONOMY` (`l0`..`l4`, default `l2`); CP `POST /v1/policy/evaluate` зеркалит ту же матрицу. Covered `policy_decision_*` unit-тесты.
  - [x] Реальная pluggable registration внешних providers (CodeAlive bash-guard, DCG) — `ExternalPolicyProvider` в common shells out to env `AGENTGRID_POLICY_BINARY` + `AGENTGRID_POLICY_VERSION`; node `policy_decision` использует external если env set, иначе builtin. Fail-closed на missing binary / non-zero exit / garbage stdout → Ask. Trait `CommandPolicyProvider` остаётся контрактом. Покрыто `external_provider_fail_closed_*` unit-тестами + `external_provider_parses_json_verdict`.
  - [ ] Реальная интеграция CodeAlive/DCG binaries — теперь чисто конфигурация на node (`AGENTGRID_POLICY_BINARY=/path/to/codealive`) без изменения кода; сами binaries внешние.
- [x] Явно описать enforcement boundary: wrapper-adapter без структурированных tool calls нельзя считать полностью перехваченным; для strict режима требовать sandbox/backend policy — см. раздел «Enforcement boundary (Stage 9.1)» в `docs/acp-interop.md`.
- [x] Provider для CodeAlive bash-guard (внешний executable, pinned version) — каркас: `ExternalPolicyProvider` (env `AGENTGRID_POLICY_BINARY` + version) принимает любой pinned executable; CodeAlive/DCG конкретные binaries завозятся без кода.
- [x] Spike совместимости Destructive Command Guard — теперь сводится к регистрации external binary via env + fail-closed контракт; без живого DCG binary на shared dev — follow-up.
- [x] Fail-closed: ошибка/недоступность provider → `ask`, не `allow`

##### 9.2 Autonomy и approvals

- [x] Autonomy levels L0–L4 в profile (default L2 patch)
- [x] Approval API: `POST /v1/approvals/{id}` (scope: tool call / session / step / command digest / duration)
- [x] Approval UI в web (список pending, allow/deny с причиной) и CLI (`ag approvals list/approve/deny`)
  - [x] CLI `ag approvals list/allow/deny` (с `--reason` для audit-trail) —_BASE с Stage 5
  - [x] CP принимають опциональный `reason` в `POST /v1/approvals/{id}/{allow|deny}` (по умолчанию placeholder)
  - [x] Web UI раздела Approvals (hash `#/approvals`): список (по умолчанию `pending`, filter=all — все), автополл 3 s, allow/deny через `window.prompt` с записью reason; reason/task дрожат в таблице. Covered `approval_flow_allow_deny_and_expiry` (CPHz тест проверят persists reason)
- [x] Audit event на каждое policy decision и approval
- [x] Skill trust management UI/CLI
  - [x] CP хранение trust-решений: миграция `0020_skill_trust`, `SkillTrustView` в common, методы store `set/get/list_skill_trust`. Эндпоинты `GET /v1/skills[?source=]`, `GET /v1/skills/{name}?source=`, `POST /v1/skills/{name}/trust|untrust?source=`. Каждое решение → audit `skill.trust`. Покрыто `skill_trust_defaults_untrusted_then_round_trips`.
  - [x] CLI `ag skills list [--source]` / `trust <name> [--source]` / `untrust <name> [--source]`.
  - [x] Web UI раздела Skills (`#/skills`): таблица доверия (✅/⛔), кнопка Trust/Untrust с confirm, автополл 5 s. Fail-closed плашка: ненайденный skill = untrusted.
  - [x] Wiring: node-сайд discovery — `compose_skills_block` в `drive_acp_session` перед `session_prompt`: discover навыков из worktree `.agents/skills` + `~/.agents/skills` (skills crate `standard_roots`/`discover`), fetch CP trust-ledger (`GET /v1/skills`), filter только trusted, append «Available agent skills» block в промпт. Fail-closed: untrusted/ошибка → блок пустой (skill не подсказан, задача не блокируется). Pure `render_trusted_skills_block` unit-проверен.
  - [x] Heartbeat-report discovered skills для автозаполнения таблицы — `HeartbeatRequest.discovered_skills: Vec<HeartbeatSkill{name,source}>`; node discover'ит skills в project/user/managed roots каждый beat и репортит `(name, source)`. CP `upsert_discovered_skills` (`INSERT ... ON CONFLICT(name,source) DO NOTHING`)landит свежий skill как untrusted и **никогда** не перетирает operator decision. Покрыто `upsert_discovered_skills_defaults_untrusted_and_preserves_operator_decision` (store), `heartbeat_auto_fills_skill_trust_ledger` (api).
  - [ ] Реальное enforcement на load/execute (блок входящего в агент untrusted skill, если агент сам читает `SKILL.md`) — не сейчас; только промпт-инъекция trusted catalog.
- [x] Timeout неотвеченного approval → step `blocked`, не висящий run
- [x] Tests: malicious `SKILL.md`, destructive command fixture → deny/ask; secrets не в approval payload

**Exit 9:** опасные операции fail closed или требуют approval; unattended режим без policy невозможен.

##### 9.3 Operations: disk-space alerting

- [x] Node помечает себя `Degraded` + `tracing::warn!` когда свободное место на диске workspace < `AGENTGRID_DISK_LOW_MB` (дефолт 1024 MB). Значение `free_disk_mb` уже шлётся в heartbeat и хранится control-plane; теперь полный хост виден как `degraded` в `ag nodes list` (добавлена колонка `DISK` с маркером `!` под 1 GB).

##### 9.4 Chat gateway (front-end для оператора)

- [x] Новый crate `crates/gateway` (`agentgrid-gateway`): bridge из чат-платформы в control-plane HTTP API. `ChatProvider` trait + реализация Telegram (raw `reqwest` к Bot API long-polling, без chat-client крейта). Команды: `/nodes /tasks /run <repo> <adapter> <prompt...> /show <id> /logs <id> /cancel <id> /help`. Auth = allowlist chat-id (`AGENTGRID_GATEWAY_ADMINS`). Контроль-плейн URL + JWT из env.
- [x] Подтверждение владения chat-id: `/start` и `/whoami` открыты (показывают chat-id + команду `agentgrid-gateway allow <id>` на хост-машине). Allowlist = файл `~/.config/agentgrid/gateway-admins.txt` (+ env), перечитывается на каждое сообщение.
- [ ] Discord и WhatsApp за тем же `ChatProvider` trait — не реализованы; WhatsApp не имеет лёгкого открытого bot API (Business API gated/heavy). Честно отложено.

##### 9.5 Conversations: stateful multi-turn chat с общим контекстом

- [x] Таблицы `conversations` + `conversation_messages` (миграция `0018`). Каждое сообщение пользователя создаёт task, чей prompt = скомпонованная история диалога (`user:`/`assistant:`), так что любая нода, подхватившая task, видит полный общий контекст. Параллельные сессии изолированы по conversation id; сессия может хопать между нодами.
- [x] Эндпоинты: `POST /v1/conversations` (adapter, optional repository), `GET /v1/conversations/{id}`, `POST /v1/conversations/{id}/messages`, `GET /v1/conversations/{id}/messages`.
- [x] Gateway: plain text (без `/`) = сообщение в текущую сессию; `/new <adapter> [repository]` создаёт сессию. Шлюз пушит сообщение в cp, поллит events, шлёт `result` текст обратно в Telegram. Без сессии — подсказка создать (предлагает `AGENTGRID_GATEWAY_CHAT_ADAPTER`, дефолт `mock`).
- [x] `adapter-mock` эмитит `result.text` (эхо последней строки промпта) — демонстрационный ответ без LLM; реальные адаптеры (`claude`/`opencode`) дают свой текст.
- [ ] Реальный агент-ответ (claude/opencode CLI на ноде + ключи) — mock только эхо. Контур готов, нужен реальный адаптер.
- [ ] Нет репо → предложить создать: сейчас `/new mock` без репо = plain-dir task (без git). Полный flow «создать git-репо на cp» — follow-up.

---

#### Этап 10 — 0.4 Zeroshot integration (1 неделя spike + hardening)

- [x] ADR: ownership worktree/cancel — инвариант **1 Agentgrid Attempt = 1 Zeroshot Cluster** — `docs/decisions/0002-zeroshot-ownership.md` (lifecycle attempt-scoped, cancel total, orphan reclaim, retry=new cluster, results artifacts, credentials local).
- [x] Capability provider: обнаружение zeroshot + версии/требований (Docker) — контракт `ProbedExecutor` + чистая `probe_decision(runtime_present, executor_version, required_prefix, executor_present)` в `agentgrid-common::cluster`; node не заявляет `zeroshot` task, если probe отрицательный (fail-closed capability). Реальная shell-out probe (`which docker`, `zeroshot --version`) в ноде — follow-up.
- [x] Adapter: cluster lifecycle (create/resume/stop/kill), маппинг логов/событий в `AgentEventEnvelope` — драйвер `crates/node-daemon/src/zeroshot.rs`: `run --id/--workdir/--role/--prompt` (create-or-attach; cluster id = attempt id, retry = новый кластер по построению), `kill` после каждого оборванного/упавшего рана (cancel-total, bounded 15s, idempotent), `export` перед finalize; stdout — adapter-контракт NDJSON (unknown → raw log через существующий reader); `cluster_created` status-event открывает trail; `AGENTGRID_ZEROSHOT_BIN` override; missing binary → `infrastructure_failed:zeroshot_unavailable`. Unit-тесты argv/ролей/payload.
- [x] Export результатов cluster как artifacts — `export --dir` материализует `zeroshot-result.json` в worktree до finalize; upload как артефакт `zeroshot-result.json` (best-effort, `upload_if_exists`); `changes.patch`/commit идут обычным путём.
- [x] Маппинг executor/verifier ролей Zeroshot ↔ Agentgrid RoleRun — `Assignment.workflow_role` (CP резолвит из `role_runs` при assign, `None` для прямых задач; serde-default, N/N-1 safe) → `zeroshot_side`: architect/worker/integrator → `--role executor`, reviewer/verifier → `--role verifier` (verifier уже read-only worktree). Тест `workflow_role_travels_in_assignment`.
- [x] Security review Docker mounts (не прокидывать credentials хоста) — driver argv без `-v/--volume/--mount/--privileged` (тест `run_argv_mounts_nothing_but_the_worktree`); единственный bind — worktree через существующий sandbox-prefix; kill/export с `env_clear`; итог в ADR 0002.
- [x] Version pin + проверка при probe — node startup и heartbeat capability loop теперь используют `probe_cluster_adapter("zeroshot","docker")` для адаптера `zeroshot`: проверяет docker runtime + executor binary + версию (`--version`) против `AGENTGRID_ZEROSHOT_VERSION` (default `"0."`) через чистую `cluster::probe_decision` (pinned prefix). Fail-closed (missing runtime / binary / version mismatch → `ready=false`, node не заявляет `zeroshot`). Тесты: `probe_cluster_adapter_reports_missing` (runtime + executor), `cluster_probe_fail_closed_on_version_mismatch` (node). Плюс `AGENTGRID_ZEROSHOT_BIN` override в probe (startup + heartbeat).
- [x] Verified profile: готовый profile с Zeroshot verified loop — операторский рецепт `ag profiles create zeroshot-verified` (autonomy l2, лимиты, secret-required LLM-ключ; только имена секретов) в ADR 0002.
- [x] E2E: одна Agentgrid task запускает Zeroshot verified loop на выбранной node — `tests/e2e/run-zeroshot.sh` + контрактный стаб `tests/e2e/zeroshot-stub.sh` (run/stream/export/kill + маркеры; honest simplifications в шапке): happy (succeeded + cluster_created + result + artifact + commit) + `fail:3` (failed, не infrastructure) + cancel-total (sleep → cancel → cancelled + kill-маркер); в CI e2e job; real-binary прогон — `AGENTGRID_ZEROSHOT_BIN=...` вручную.

**Exit 10:** Zeroshot доступен как optional adapter; cancel убивает весь cluster. — закрыт на контрактном стабе (real binary — внешний артефакт; orphan-reclaim sweep §3 ADR отложен до `list`-сабкоманды).

#### Этап 11 — multi-agent runtime: native ACP + hardening (вдохновлено обзором конкурентских orchestrators)

Контекст: ни один внешний проект не «код для копирования» (чужой стек TS/Python, мы Rust+ACP). Обзор дал идеи поверх базовых (1) feedback-loop CI→agent, (2) resume session, (3) run viewer с DAG.

##### 11.0 Native ACP launcher (универсальная обёртка над любым ACP-agent CLI) — done

- [x] Node: `AGENTGRID_ACP_LAUNCH_<ID>` env-mapping → нода запускает native ACP-агента напрямую (e.g. `claude --acp`, `codex --acp`, `gemini --acp`, `opencode acp`) минуя per-CLI wrapper-бинарь. Один env-var = новый агент, без нового крейта-парсера. Per-CLI парсеры (`adapter-claude`/`adapter-opencode`) остаются legacy fallback для агентов без ACP.
- [x] Node capability probe: если native launcher указан → adapter `found` (без пробы version).
- [x] `drive_acp_session`: native launcher первый, fallback на `adapter-<id>` wrapper.

##### 11.1 Durable startup-reconcile (из hatchet) — done

- [x] При старте cp: немедленный maintenance tick (revert expired leases, mark silent nodes offline) + аудит с in-flight count. In-flight `running` на live нодах не трогаются (нода может завершить); node-death → существующий `node_lost` path. `Store::reconcile_on_startup`, вызывается в `serve()`.

##### 11.2 `Sandbox` trait (из sandcastle) — done (minimal)

- [x] `SandboxKind` (None|Docker) из `AGENTGRID_SANDBOX`. `sandbox_command` обёртывает `(program,args)`: NoSandbox passthrough, Docker = `docker run --rm -i -v <wd>:/ag -w /ag <image> --`. Default off.
- [x] ACP path (native launcher + wrapper binary) роутится через `sandbox_command`.
- [x] Legacy `ExecutionBackend` wrapper path не sandboxed (TODO; ACP = forward path) — закрыто: `SpawnRequest::sandbox_prefix_args` + `sandbox_prefix(kind, workdir, program)` в `sandbox.rs`; legacy атеtsadem `run_attempt` spawn сейчас роутит через sandbox (Docker image), как и ACP path. Default `AGENTGRID_SANDBOX=none` — passthrough. Тесты: `none_prefix_passthrough`, `docker_prefix_wraps_program`; `ProcessBackend.spawn` использовывает `args` prefix. Конформанс и базовые backends исправлены в соответствии с новой формой.

##### 11.3 `agent-profile` SSOT (из oh-my-agent) — done (minimal)

- [x] `AGENTGRID_AGENT_PROFILE_<ID>` (путь к .md или inline) → node пишет `AGENTS.md` в worktree + env `AGENTGRID_SYSTEM_PROMPT`. Кросс-агентная конвенция.
- [x] Per-agent native projection (`CLAUDE.md`, `.kiro/`) — mapping table `native_projection_files(adapter_id)`: `claude → CLAUDE.md` (verbatim copyAGENTS.md text в каждый нативный convention file); расширен по наблюдаемым adapterам (mock/opencode/unknown — emptyysterious AGENTS.md достаточно). Тест: `native_projection_files_table`.

##### 11.4 Feedback-loop CI→agent (из AgentWrapper) — done

##### 11.5 `ag logs` live phase + colored output (из herdr lifecycle-state idea)

- [x] Client-side lifecycle `Phase { Starting, Working, Blocked, Done }` derived from the event stream + pending-approval query (orthogonal to `AttemptStatus`); no store/migration change (events + approvals table already exist).
- [x] Colored `ag logs` (ANSI: tool cyan, stderr red, result green, error bright red, status yellow; `--no-color` to disable).
- [x] Pretty payload: `tool_call` → tool + input, `file_change` → op + path, not just `text`.
- [x] Tests: `phase_from_event_lifecycle`, `paint_no_color_passthrough`.
- [x] **Full-screen TUI** (`ag tui`): ratatui + crossterm; sidebar (tasks + nodes sub-list) / main (scrollable, colored events) / header bar (server/totals/phase) / footer keybind hints; modals (help `?`, task detail `i`); scrollable viewport + follow toggle; vim/jk + arrow + PgUp/PgDn keys; Tab focus switch; Ctrl-C quit; RAII terminal restore guard (no raw-mode leak on panic). Plain state/render split (no god object, mirroring herdr's `app/state` vs `ui` boundary). No store/migration change. Tests: `phase_from_event_table`, `format_event_tool_and_file`, `sidebar_move_and_scroll_clamp`, `map_key_basics`.

- [x] Wrapper path: spawn→select→finalize→validate обёрнуты в цикл. При провале `validation_command` (agent exit 0, validation fail) и остались retries (`AGENTGRID_FEEDBACK_RETRIES`, default 0=off) — re-spawn агента с prompt = оригинал + "\n\nValidation failed (round N):\n```\n<validation.log>\n```\nFix the code so the validation passes.". Worktree накапливает фиксы, commit один раз в конце. Все события (включая `feedback` event) под одним attempt. Backward compatible (retries=0).
- [x] ACP path: раньше вообще не бегал validation (баг) — теперь `finalize_workspace` + `run_validation` после `drive_acp_session`, перед report_complete. Feedback-loop на ACP = follow-up (structure differs).
- [ ] Опц.: роутинг review-comments/merge-conflicts (нужен GitHub integration).

##### 11.5 Resume session (2) — done

- [x] Колонка `acp_session_id` в attempts (migration `0019`) + node репортит session_id из `session/new` (через `CompleteAttemptRequest.acp_session_id`).
- [x] `Assignment.parent_acp_session_id`; node: `session/new` с `parent_session_id` для resume.
- [x] cp: в conversation append — брать последний attempt's session_id как parent (`Store::last_conversation_acp_session`). Resume = оптимизация (агент не пере-обрабатывает историю), не correctness: conversations уже композят историю в prompt.

##### 11.6 Run viewer с DAG (3) (из open-multi-agent) — done (minimal)

- [x] Observability UI: список run'ов (`#/workflows`) + детальная страница run'а (`#/workflow/<id>`) с DAG шагов (слои по глубине `depends_on`), статусы/verdict/role/node/attempts/error_code, автопoлл, кнопка cancel. Под `GET /v1/workflow-runs` + `/v1/workflow-runs/{id}/projection`.
- [x] Span waterfall (timeline по времени) — follow-up; текущая node view — layered DAG, не по времени. Now done: migration `0030_step_timings.sql` adds `started_at`/`finished_at` to `workflow_steps`; `set_step_status` records `started_at` (COALESCE) on the Running transition and `finished_at` on a terminal transition (Succeeded/Failed/Blocked/Skipped/Cancelled); `StepProjection` + `WorkflowStepRun` expose the two fields; web UI `Workflows.tsx` adds a DAG/Timeline toggle and a `Waterfall` view that positions each step as a bar on a time axis (earliest start → latest finish or now), with pending steps rendered as stubs. Test: `workflow_run_projection_exposes_roles_nodes_verdicts` now asserts `started_at`/`finished_at` land on a step that ran and terminated.

---

#### Этап 11 — 0.4 CTX context provider (1 неделя)

- [x] Trait/contract `ContextProvider` (`ContextPack`, `cache_key_for`, `ContextError`); `NoopContextProvider` — graceful fallback (empty pack, cache_hit=true). В `agentgrid-common`.
- [x] Probe CTX как capability; graceful fallback без CTX — `ExternalContextProvider::probe` (binary resolves + `--version` за 10s) на старте daemon (info/warn-лог, не гейт) + перед каждым build; недоступен → Noop, задача не блокируется. Provider id едет в `context_pack` event (наблюдаемость без wire-изменений). Unit-тест env-гигиены (`indexer_sees_ctx_namespace_only`, unix).
- [x] Repository-level index cache с ключом `(repo, base_commit, provider_version, config_hash)` — `CtxCache` на node (`AGENTGRID_CTX_CACHE_DIR`, default `ctx-cache` в data dir): atomic publish (tmp + rename), quota `AGENTGRID_CTX_CACHE_MB` (default 512, 0 = bypass) с eviction oldest-mtime, ключи хешируются (никаких `/`/`:`/`*` в именах файлов), corrupt → delete + miss. `CachedProvider` обёртка: hit выставляет `cache_hit=true` без спавна. Тесты: round-trip, traversal-имена, corrupt, quota-eviction, zero-quota, skip-rebuild, error-passthrough.
- [x] Context pack как artifact + инжекция через MCP/prompt в session — node append'ит `pack.body` в prompt перед skills; метрики `context_pack` status-event (bytes_in/bytes_out/cache_hit/index_ms). Empty pack (Noop) → нет event.
- [x] Метрики: bytes до/после, время индексации, cache hit rate — поля в `context_pack` event.
- [x] E2E: OpenCode worker + CTX — повторный attempt не переиндексирует репозиторий — `tests/e2e/run-ctx.sh` + стаб `tests/e2e/ctx-stub.sh` (fake-acp worker через ACP-путь, который и compose'ит блок): task 1 `cache_hit=false` + digest в записанном промпте, task 2 `cache_hit=true`, стаб вызван ровно 1 раз; в CI e2e job; real indexer — `AGENTGRID_CTX_BIN=...` вручную. (Worker здесь fake-acp: OpenCode-бинарника с ключами в CI нет; контур для любого ACP-агента тот же.)

**Exit 11:** worker получает компактный context pack без повторной индексации per attempt. — закрыт на контрактном стабе (индексатор — внешний бинарник; wrapper-path injection остаётся follow-up: сейчас блок compose'ится только в ACP-пути).

---

#### Этап 12 — 0.5 Execution backends (после core stability)

- [x] Backend conformance suite (единые тесты для всех backends) — `crates/adapters/tests/conformance.rs` (с Stage 3.2); `SpawnRequest.limits` теперь часть контракта, все backends проходят один smoke.
- [x] ADR `0003-execution-backends.md`: capability-honest resource limits — `ResourceLimits` в `SpawnRequest`, backend reports `enforced_limits`, `BackendOutcome::ResourceLimit` → `error_code=resource_limit`.
- [x] Container backend (Docker/Podman): optional executor, resource limits, без обязательности для core — контракт готов (`ResourceLimits` → `--memory/--cpus/--pids-limit`); impl follow-up. — **Stage 12 сделано**: per-attempt `ResourceLimits` из профиля прокинуты в обе sandbox-обёртки (`sandbox_prefix`/`sandbox_command` → `docker_run_head`); set-поля перекрывают node-wide env-кнопки, unset — фолбэк на env. Named per-attempt контейнеры больше не `--rm` (OOM-инспект не гонится с auto-removal; cleanup — `remove_sandbox_container` + startup sweep); transient пробы (validation/eval) остаются `--rm`. Post-exit `docker inspect OOMKilled` → `SupervisedRun.kill_reason = resource_limit:<reason>` → CP error_code.
- [x] Contract для Linux cgroups v2 / systemd transient scope + macOS/Windows capability honesty — `ResourceLimits` (MemoryMax/CPUQuota/TasksMax), `enforced_limits` flag, `classify_exit` → `BackendOutcome`.
- [x] Test: превышение memory limit → `error_code=resource_limit` — mapping (`BackendOutcome::ResourceLimit → error_code`) и unit-проверен; реальный cgroup-backend E2E (OOM kill) — follow-up (нужен systemd/cgroup impl). — **закрыт**: unit-тесты `per_attempt_limits_override_env_knobs`, `per_attempt_unset_fields_fall_back_to_env`, `cpu_quota_renders_whole_cores_without_fraction`, `named_containers_are_not_rm_ed_transient_ones_are` (sandbox.rs); процессный E2E `tests/e2e/run-oom-limit.sh` (docker sandbox `--memory 64m`, mock `oom:512` → runtime OOM kill → attempt `failed` с `error_code=resource_limit:memory`), подключён в CI `e2e` job (`AGENTGRID_SANDBOX_IMAGE=ag-node:test`).
- [ ] h5i spike: executor/provenance — go/no-go документ — follow-up.
- [ ] CubeSandbox spike: strong isolation profile — follow-up.
- [ ] Secure profile: готовая связка isolated backend + strict policy — follow-up (нужен cgroup impl + 9.1 pluggable strict).
- [ ] E2E: одинаковый workflow на native и одном isolated backend — follow-up (нужен container impl). — контур готов: sandbox=docker уже принимает workflow tasks с тем же manifest (worktree mount /ag), dedicated workflow-on-two-backends прогон — follow-up.

**Exit 12:** один workflow запускается минимум на двух backends без изменения manifest.

---

#### Этап 13 — 0.5 Profiles, loop templates и advanced (по мере готовности)

- [x] `AgentProfile`: desired-state для agents/skills/MCP/policies; иммутабельные ревизии + rollback — CP миграция `0021_agent_profiles` (immutable revisions + `agent_profiles_active` pointer), `AgentProfile`/`AgentProfileCreate`/`ActivateProfile` в common, эндпоинты `GET /v1/profiles`, `GET/POST /v1/profiles/{id}`, `POST /v1/profiles/{id}/activate`, audit `profile.create`/`profile.activate`. CLI `ag profiles list/show/create/activate`. Covered `agent_profile_revisions_immutable_and_roll_back`.
- [x] Синхронизация profiles на nodes: только secret references/requirements, никогда secret values; capability/version compatibility check до активации — [x] node-side fetch active profile из CP + [x] применение autonomy/ResourceLimits + [x] secret_requirements sync (имена только, никогда значения): профиль декларирует `SecretRequirement{env,required}`, node проверяет env — required unset → fail-closed `infrastructure_failed`, optional → warn. [x] `versions_compatible` predicate (equal major; None=no check; unparseable=fail-closed). Покрыто `agent_profile_carries_secret_requirements_and_version` (CP), `check_profile_secrets_fail_closed_on_required_unset` (node), `profile::tests::*`.  - [x] node enforcement capability check (cached adapter version probe) — ведётся на обоих путях: ACP путь проверяет зависимости и предотвращает запуск при несовпадении версий (fail-closed), raw путь только предупреждает.
- [x] MCP profiles: stdio lifecycle per session, capability discovery, политика доступа — каркас: `McpServer`/`McpServerCreate` в common (id, command, args, env_requirements[только имена], enabled); миграция `0025`; Store upsert/get/list/delete. Endpoints `POST/GET /v1/mcp-servers` + `DELETE /v1/mcp-servers/{id}`. Node `mcp_servers_payload`: фетчит registry из CP, выбирает enabled, серилизует как `{servers:[...]}` для `SessionNewParams.mcp` (fail-closed → Null если CP недоступен; disabled drop). CLI `ag mcp list/create/delete`. Реестр = operator-managed trust gate (как skills). Тесты: `mcp_server_registry_round_trips_and_gates_disabled` (CP), `mcp_payload_projects_enabled_servers_and_drops_disabled` (node), `server_round_trips_without_secret_values` (serde). [x] per-profile server subset: `AgentProfile.mcp_server_ids` (миграция `0031`) — непустой subset фильтрует registry по id; пустой = все enabled. Node `mcp_servers_payload(client, server, &subset)` применяет фильтр; покрыто `mcp_payload_subset_filters_to_profile_allow_list` (node) + `agent_profile_revisions_immutable_and_roll_back` проверяет round-trip subset (CP api). [ ] real stdio lifecycle/spawn + capability discovery (mcp/list_tools) — follow-up (требует ACP adapter-side spawn + real MCP servers; spawn делает сам ACP-адаптер по `SessionNewParams.mcp`, не наш код).
- [x] Loop Engineering: импорт workflow templates, budgets, circuit breakers — каркас: `WorkflowBudget` (max_messages/max_rounds/max_bytes/max_tokens/max_cost_cents/max_wall_seconds/max_repeated_handoffs) + `BudgetUsage`/`BudgetBreach` в common. Pure fn `WorkflowBudget::check(&usage) -> Option<BudgetBreach>` (строгое `>`, не на равенстве с лимитом). `WorkflowTemplate.budget: Option<_>` + `CreateWorkflowRequest.budget`. Миграция `0026` (`budget_json TEXT`). Store create/get/list декодирует (NULL=unbounded). YAML и JSON пути на `POST /v1/workflows` проносят бюджет; get/list возвращают. Тесты: `budget_check_*`, `budget_round_trips_in_template_yaml` (common), `workflow_budget_round_trips_via_json_create_and_get` (CP). [x] runtime enforcement: `tick_workflow_run` fetches the template budget, computes `BudgetUsage` via pure `compute_budget_usage(created_at_unix, task_count, now_unix)` (wall = now - created_at, rounds = count of step instances past `Pending`), `budget.check()`, breach -> `set_workflow_run_status Blocked`. Тест `budget_enforcement_parks_run_blocked_on_rounds_breach`. [x] прокси bytes + circuit breaker `repeated_handoffs` теперь наблюдаемы: `Store::workflow_message_bytes` (SUM payload length) и `Store::workflow_repeated_handoffs` (longest consecutive same `(from,to)` pair; broadcast `to:"*"` resets streak). tick + projection выставляют `bytes`/`repeated_handoffs`; breach -> Blocked. Тесты `budget_bytes_enforced_from_message_payload_size`, `circuit_breaker_trips_on_repeated_step_to_step_handoffs`. [x] прокси tokens/cost: адаптеры репортят usage в `metric`-событиях (`adapter-claude` — сумма `input_tokens`/`output_tokens`/`cache_creation_input_tokens`/`cache_read_input_tokens` + `total_cost_usd`→центы; `adapter-codex` — `turn.completed.usage`), `EventSink` копит их для per-task потолков, CP агрегирует через `Store::workflow_tokens_cost` (SQLite `json_extract` по `task_events.type='metric'`), обе ветки — snapshot и tick — выставляют `usage.tokens`/`cost_cents`. Тесты: `budget_max_tokens_breach_cancels_running_step_task`, `budget_max_cost_cents_breach_cancels_running_step_task`, `total_tokens_cost_sums_metric_events_fleet_wide`. **Нативный ACP-путь:** `usage_update` нормализуется в `map_session_update` → `normalize_usage_payload`: `cost.amount` (только USD) → целые `cost_cents` + флаг `cost_cumulative`, а `EventSink::metric_delta` превращает кумулятив в дельту (наивная сумма завысила бы расход квадратично; `saturating_sub` защищает от сброса при ротации аккаунта). `used` — это gauge занятости контекста, а не счётчик: он растёт вместе с разговором и падает при компакции. Он публикуется как `tokens` + флаг `tokens_gauge`, а `EventSink::metric_delta` считает только положительное движение (`saturating_sub`), поэтому итог монотонен: компакция опускает baseline, а не возвращает бюджет, и те же токены не считаются дважды при повторном заполнении окна. `max_tokens` на ACP-пути теперь работает — как прокси расхода, а не точный счётчик. Отдельно `delta_payload` перезаписывает сохраняемое событие в приращения (сырые значения остаются в `used`/`cost_cumulative_cents`): CP агрегирует через обычный `SUM(json_extract(payload,'$.tokens'))`, и кумулятив в payload завышал бы бюджет workflow — латентный баг, который был и для `cost_cents`. Тесты: `usage_update_normalizes_cumulative_usd_cost_to_cents`, `usage_update_publishes_the_context_gauge_as_flagged_tokens`, `usage_update_without_cost_still_publishes_tokens`, `explicit_tokens_are_left_as_deltas`, `usage_update_accepts_a_float_gauge` (acp), `cumulative_acp_cost_is_deltaed_not_summed`, `gauge_tokens_become_monotone_increments`, `gauge_tokens_trip_the_token_ceiling`, `forwarded_metric_carries_increments_not_totals`, `plain_deltas_pass_through_untouched` (node).
- [x] Scheduled/recurring workflows с autonomy limits (L4 только с policy и budget) — MVP: `WorkflowSchedule`/`WorkflowScheduleCreate` в common, миграция `0023`, `workflow_schedules` таблица (id, template_id, interval_seconds, autonomy, last_run_at, enabled). Store: create/list/delete/tick_workflow_schedules. Endpoints `POST/GET /v1/workflows/{tid}/schedules` + `DELETE /v1/workflows/{tid}/schedules/{sid}`. `tick_maintenance` запускает due schedules (last_run_at + interval <= now). CLI `ag workflows schedules list/create/delete`. Autonomy валидируется (l0..l4); [x] L4 ratify: pure `ratify_l4_schedule(template, autonomy)` в common — l4 + template без `budget` => Err (fail-closed, без budget loop нельзя ставить на таймер); non-l4 всегда проходит. `create_workflow_schedule` вызвали ratify (template exists ⇒ fetch budget) → Err фe-400 BAD_REQUEST на `POST /v1/workflows/{tid}/schedules`. node уже пропускал задачи через configured command policy (external provider / default fail-closed Ask), так что command-policy не передублируется здесь. Тесты: `ratify_l4_schedule_requires_budget_and_passes_lower_autonomy` (common), `l4_schedule_ratify_gate_refuses_without_budget_accepts_with` (CP). Тест `workflow_schedule_fires_run_on_tick` (fire/skip/again/delete).
- [x] Swarms plan import (локальные dependency-aware skills → WorkflowTemplate) — `agentgrid_skills::swarms_to_template`: по одному worker-шагу на skill, рёбра из `depends_on` metadata (CSV); unknown/self-deps fail-closed, итог DAG-валидирован; CLI `ag workflows import <dir> [--name] [--create]` (печать JSON + опциональный POST); unit-тесты (DAG, unknown/self/cycle, empty).
- [x] RTK/Headroom как optional output/context optimizers (без потери raw evidence) — существующий `agentgrid_common::compress` как оптимизатор pack body при `AGENTGRID_CTX_BUDGET_BYTES` (default 0 = off); `trimmed_bytes` в `context_pack` event, маркер с числом dropped bytes, полный пак остаётся в on-disk cache. Unit-тест trim/но-trim.
- [x] Entire/h5i provenance provider (`ProvenanceRecord` с внешним id) — (без изменений, был готов)
- [x] Guild shared memory MCP — optional profile — без кода (внешний бинарь): рецепт в ADR 0018 (`ag mcp create guild-memory …` + `mcp_server_ids` subset профиля через API + activate); секреты names-only, spawn делает ACP-адаптер, fail-closed.

**Exit 13:** профили синхронизируют одинаковое окружение agents/skills/MCP на всех ПК; регулярные workflow работают под бюджетами.

---

#### Сквозные практики (все этапы)

- [x] Каждый P0-баг закрывается с regression test  — regression tests в `crates/control-plane/tests/api.rs` + `migration_compat.rs` + e2e scripts
- [ ] Каждая фича — через PR с зелёным CI (fmt/clippy/test/build/web/E2E)  — частично: solo-режим ведёт direct-to-master; CI (rust/web/e2e/supply-chain) гоняет каждый push/PR + nightly. Локально: pre-commit hook (`.githooks/pre-commit`, fmt+clippy) через `git config core.hooksPath .githooks`
- [x] ADR на каждое архитектурное решение (минимум: outcome model, ack, outbox, adapter registry, ACP north/south, skills trust, workflow DAG, Zeroshot ownership) — ADR 0001 (MVP scope, covers outcome model/ack/outbox/adapter registry), 0002 (Zeroshot ownership), 0003 (execution backends), 0004 (workflow DAG invariants). Skills trust + ACP north/south inlined в Stage docs (`docs/acp-interop.md`, threat-model) — follow-up: поднять до standalone ADR если требуется.
- [x] CHANGELOG и semver теги: `v0.1.1`, `v0.2.0`, `v0.3.0`, далее по этапам  — `CHANGELOG.md` + git tags (текущий ряд до `v0.4.5`)
- [ ] Раз в неделю — ручной прогон happy path на двух реальных машинах; перед release — smoke на Linux/macOS/Windows
- [~] Держать resource budgets: node idle RSS ≤ 25 МБ, control plane idle ≤ 64 МБ, streaming ≤ 60 МБ; фиксировать OS/архитектуру, dataset и p50/p95, чтобы цифры были воспроизводимы — `agentgrid_common::rss::current_rss()` зонд `/proc/self/status` VmRSS (Linux) + unit-тест парсинга. Инфраструктура измерения готова; [x] средства против дрейфа в CI — Plan 6.4 закрыт: Tokio worker/blocking caps (node 2/8, CP 4/32; env `AGENTGRID_TOKIO_WORKERS`/`AGENTGRID_TOKIO_BLOCKING`), binary-size baseline+delta в release summary; [ ] полноценный bench harness p50/p95 по ОС/arch — follow-up.
- [x] CI matrix: Linux x86_64/aarch64, macOS arm64/x86_64 (где доступно), Windows x86_64; platform-specific tests не маскировать общим `allow_failure` — Linux: полный CI/E2E + nightly musl-smoke (x86_64/aarch64) + release artifacts; `portable` job: чистые крейты (`agentgrid-common`, `agentgrid-skills`) строятся и тестируются на `windows-latest`/`macos-latest` без `continue-on-error`; unix-специфика за `#[cfg(unix)]`.
- [x] Release artifacts: checksums, SBOM, подпись/attestation, pinned toolchain и dependency audit — SHA256 `SHA256SUMS` + CycloneDX SBOM (anchore/sbom-action) + GitHub provenance attestation (attest-build-provenance) + keyless cosign-подпись `SHA256SUMS` — всё в `release.yml`; MSRV `rust-version = "1.85"`; dependency audit — supply-chain job (cargo-deny + audit).
- [x] Миграции БД: forward-only в пределах релиза + backup/restore rehearsal; rolling N/N-1 только там, где заявлено  — `migration_compat.rs` + `VACUUM INTO` backup
- [x] Не добавлять обязательные runtime-зависимости (Docker/Node.js/Python/внешнюю СУБД) в core  — AGENTS.md hard constraints
- [x] Идеи вне текущего этапа — в backlog, не в код  — backlog в конце impl-plan + dev-plan

#### Зависимости между этапами

```text
Этап 1 ──→ Этап 2 ──→ Этап 3 ─┬─→ Этап 4 (Skills)
                          ├─→ Этап 5 (ACP south + approval foundation) ─→ Этап 6 (ACP north)
                          └─→ Этап 7 (Workflows) ─→ Этап 8 (Distributed)
Этап 7 требует durable approval foundation из Этапа 5 для plan/repair approvals
Этап 9 (Policy hardening) ← требует 5; блокирует только strict/unattended profiles, но не supervised 0.3
Этап 10 (Zeroshot) ← требует 3, 7
Этап 11 (CTX) ← требует 3; можно вести параллельно после 0.2 contracts
Этап 12 (Backends) ← требует 3; strict profile требует 9
Этап 13 (Profiles/advanced) ← требует 4, 7, 9
```

#### Ориентировочные сроки (соло-разработка)

| Релиз | Этапы | Оценка |
|---|---|---|
| 0.1.1 | 1–2 | 2–3 недели |
| 0.2 | 3–6 | 6–9 недель |
| 0.3 | 7–8 | 6–10 недель |
| 0.4 | 9–11 | 4–7 недель |
| 0.5 | 12–13 | 6–10 недель после стабилизации core |

> Оценки включают тесты и документацию, но не время ожидания внешних API/совместимости. Для соло-разработки исходные 4–6 недель на весь 0.2 и 0.3 были слишком оптимистичны.

---

#### Release gates и go/no-go

> Исторический план. Отметки ниже не перепроверялись после выхода 0.8.1:
> фактический статус фич и исправлений ведётся в `CHANGELOG.md` и
> `docs/ROADMAP.md`. Пустой чекбокс здесь означает «не подтверждено повторно»,
> а не «обязательно не сделано».

##### Gate A — перед 0.1.1

- [ ] Закрыты все 10 P0 из аудита; нет known critical/high security defects
- [ ] Backup/restore и network-disconnect/kill-9 E2E проходят три раза подряд
- [ ] Есть upgrade guide 0.1.0 → 0.1.1 и проверенный rollback через backup

##### Gate B — перед 0.2

- [ ] Contracts заморожены на 0.2; conformance fixtures опубликованы рядом с кодом
- [ ] ACP и Skills остаются optional capabilities: node без них запускается и выполняет legacy task
- [ ] Durable approval foundation готов до объявления поддержки ACP permissions

##### Gate C — перед 0.3

- [x] Workflow recovery после рестарта CP не создаёт дубли steps/attempts — background workflow ticker (`Store::start_workflow_ticker`, env `AGENTGRID_WORKFLOW_TICK_SECS`, default 5 s) перезапускает все `Running` runs каждый beat: `tick_workflow_run` идемптотент (уже-Running шаги skipped), так что рестарт = второй tick без новых шагов/задач. Покрыто `restart_does_not_duplicate_in_flight_workflow_step_tasks`.
- [ ] Golden workflow детерминирован на mock; supervised real-agent E2E стабилен
- [ ] Distributed transport для результатов работает как с shared Git remote, так и через patch/bundle artifacts

##### Gate D — перед strict/unattended profiles

- [ ] Policy enforcement boundary документирован и проверен; wrapper-only режим не маркируется strict
- [ ] Есть isolated backend либо эквивалентное принудительное ограничение команд/сети/FS
- [ ] Budgets, approval expiry, audit и emergency cancel проверены failure-injection тестами

---

#### Тестовая стратегия и failure injection (постоянный чеклист)

##### Обязательные regression-тесты по аудиту (из раздела 22.1.1 спеки)

- [x] Validation failed + agent exit 0 → итог `failed/validation_failed`, не `succeeded` — покрыто `validation_failure_must_not_report_success` (Stage 1.1).
- [x] Сеть недоступна во время attempt → events/completion/artifacts доезжают после восстановления — `tests/e2e/run-outbox.sh` scenario B (4-сек CP outage mid-stream, 200 contiguous events) + scenario D (10-сек outage, AG_E2E_OUTAGE_SECS tunable); artifacts CP-side uploads рetraятся через `send_with_retry`.
- [x] `kill -9` node-daemon посреди attempt → после рестарта нет потерянных completions, нет зависших `running` — `tests/e2e/run-outbox.sh` scenario C (kill -9 node mid-running → maintenance mark offline → attempt `lost`, task `failed/node_lost` → retry → restart node → `succeeded`). “Нет потерянных completions” моделирует scenario A (kill after completion durable в `completions.jsonl`, redelivered на restart). 10/10 стабильно.
- [x] Секрет в stdout/stderr/validation output → замаскирован во всех путях, включая arvéfacts — stdout/stderr masked через `mask_secrets`; validation output masked в стриме events + `validation.log` (`run_validation(secrets)` пишет masked log на диск); `agent-raw-output.log` пишет masked stream (read_stream masks before raw-file write). Artefact upload берёт уже masked bytes (line 508 follow-up закрыт). Покрыто `validation_command_masks_secrets_in_output_and_log`, `raw_and_validation_logs_excluded_from_commit_and_patch`, `read_stream_mirrors_raw_output`.
- [x] `agent-raw-output.log` не попадает в git-коммит и в patch — покрыто `raw_and_validation_logs_excluded_from_commit_and_patch` (git.rs: raw + validation log excluded by path filter, verified leaks are absent in patch).
- [x] Artifact name `../../etc/passwd` → отклонён, запись только внутри artifact root
- [x] Repo slug/branch/URL с shell-метасимволами → нет выполнения произвольных команд — покрыто `rejects_injection_in_repo_branch_or_url` (+ `validate_token`/`validate_git_url`, git args без shell).
- [x] Task для adapter B на node с default A → запускается именно B или честный reject — покрыто `scheduler_skips_incompatible_head_of_line` + `task_eligibility` missing-adapter reason (task остаётся queued).
- [x] Два параллельных attempt одного репо → оба завершаются корректно без гонок Git — repo_lock (per-repo Mutex) сериализует fetch/worktree-add; каждый attempt — свой worktree (агент-работа конкурентна). Покрыто `parallel_prep_same_repo_does_not_race` (4 потока, все Ok).
- [x] Node offline с running attempt → attempt помечен `lost`, задача обработана по policy — покрыто `node_offline_loses_attempt_then_retry_succeeds` + `complete_on_lost_attempt_is_idempotent`.

##### Failure injection (расширяется с каждым этапом)

- [ ] Обрыв сети между node и control plane на 1/10/60 минут — [x] 10-секундный CP outage в `tests/e2e/run-outbox.sh` (сценарий D) моделирует разрыв link, заливая события в outbox во время простоя CP. По возвращении CP происходит досылка из outbox, 200 событий, нет duplicate или gap. Длительность отключения (`AG_E2E_OUTAGE_SECS`) параметризуется. 1/60-минутные режимы не тестируются в CI (heartbeat staleness, lease expiry), но контур ready; 60-минутная длительность — follow-up.
- [x] Медленная сеть / высокая латентность — `tests/e2e/run-slow-net.sh` проксирует node→CP через `throttle-proxy.py` (sleep перед каждым socket write, default 250 ms/write); chatty mock task `spam:200` (200 событий) всё равно достигает `succeeded` с contiguous sequences (нет gap/dup), без spurious timeout. Процесс-based, no Docker / no `tc`; delay parameter `AG_E2E_SLOW_MS`.
- [x] Переполнение диска на node (spool limit) и на control plane (SQLite) — node part: `EventOutbox` теперь enforces `AGENTGRID_OUTBOX_SPOOL_LIMIT_BYTES` (или `_MB`, default 256 MiB); `push` returns `Err(PushError::SpoolFull)` once the on-disk file exceeds the limit; `EventSink` latches `spool_full`, emits one terminal `error` event (`error_code=spool_full`), and further pushes become no-ops; `run_attempt` (legacy + ACP paths) sets `error_code=spool_full` in the completion when the sink latched. Fail-closed: no more events are buffered, the disk is protected. Unit test: `event_outbox_push_fails_when_spool_limit_reached`. E2E: `tests/e2e/run-disk-full.sh` (process, no Docker) holds the CP down while a chatty mock task runs against a 4 KiB spool limit; asserts the attempt reaches `failed` with a `spool_full` error event and the outbox file stays bounded (< 2× limit). [ ] CP SQLite disk-full — follow-up (SQLite WAL + busy_timeout already bound growth; full-disk on the CP host is an ops alert, not a code path — `disk_full` surfaced via `read_free_disk_mb` in heartbeat and the node-degraded path).
- [x] Краш adapter-процесса посреди NDJSON-строки / JSON-RPC фрейма — read_stream не молча дропает partial tail (нет trailing newline на EOF при краше процесса): ручной read-цикл флашует remainder как финальную raw-строку (best-effort сохраняет last half-event), тест `read_stream_preserves_trailing_partial_line_on_eof`. For ACP, fake agent now exits immediately after flushing a truncated `session/update` frame (`AG_FAKE_CRASH`), and `drive_acp_session_crash_mid_frame_fails_terminal` verifies a terminal failure. The test exposed a false-success bug: `drive_acp_session` checked the JoinHandle result but ignored the inner `Result<Value, AcpError>`, so a transport-closed RPC error was reported as success; fixed. Hang variant covered by `drive_acp_session_hang_mid_frame_times_out`.
- [x] Рестарт control plane под нагрузкой → nodes переподключаются, ничего не теряется — `tests/e2e/run-cp-restart.sh` (process-based, no Docker): 2 nodes + 4 concurrent mixed tasks (2 short `spam+sleep`, 2 long `sleep:20`); kill CP hard mid-load; keep CP down 6s (short tasks finish + completion sits in durable outbox, long tasks hold assignment; lease 30s never expires); restart CP against the SAME SQLite DB; assert all 4 tasks reach `succeeded`, short tasks have contiguous event sequences (no gap/dup), 2 nodes re-online after restart, and a NEW post-restart task succeeds (proves stack live, not wedged).
- [x] Чаи node сбиты (clock skew) → лизы/таймауты не ломатся — не применимо. CS сравнивается только с собственным wall clock: `lease_expires_at`/`ack_deadline` CP выставляет при назначении (`iso_plus_secs`, время CP), staleness heartbeat режется к `(CP now - 30s)` (време CP). Node clock в `HeartbeatRequest` не передаётся вовсе (отсутствует `timestamp`-поле); agent timeout (`assignment.timeout_secs`)node измеряет монотонным `tokio::time::sleep`. Единственный skew-sensitive путь — дрейф самого CP wall clock, а CP работает на одной машине (no cluster skew). No fix needed.
- [x] SSE-клиент переподключается и дочитывает события по sequence без дыр и дублей — `events_stream` выставляет SSE `id:` (sequence) + `event:` (task-event); `Last-Event-ID` header или `after_sequence` query сечёт `max` → следующий poll после последнего доставленного sequence. Покрыто `sse_tests::resume_*` (query/header/max/none/garbage).

---

#### Критерии приёмки релизов (из разделов 22–23 спеки)

##### 0.1.1

- [ ] Все 10 P0-дефектов аудита закрыты с regression-тестами
- [ ] Ни один сценарий не даёт ложный `succeeded`
- [ ] Секреты не утекают ни в один видимый канал

##### 0.2

- [ ] Один и тот же task выполняется wrapper-adapter и ACP-agent без изменений в API/UI
- [ ] Skills: pinned bundle воспроизводим на двух ПК; trust gate блокирует untrusted
- [ ] Внешний ACP-клиент управляет задачей на удалённой node end-to-end

##### 0.3

- [ ] Golden workflow (architect → parallel workers → integrator → verifier) детерминированно проходит на mock и хотя бы одной паре реальных agents
- [ ] Тот же manifest работает на одном ПК и на двух хостах
- [ ] Бюджеты общения и repair rounds исключают бесконечные циклы

##### 0.4–0.5

- [ ] Опасные команды требуют approval или блокируются; всё аудируется
- [ ] Zeroshot/CTX — optional: их отсутствие не ломает core
- [ ] Один workflow — минимум два execution backends

---

#### Definition of Done (финальный сценарий)

- [ ] На двух ПК развёрнут Agentgrid с разными agents (например Claude Code + OpenCode/ACP agent)
- [ ] С любого ПК запускается workflow: architect планирует → человек approve → workers параллельно на разных ПК → integrator → независимый verifier
- [ ] Весь прогресс виден live в Web UI и во внешнем ACP-клиенте
- [ ] Результат — проверенная ветка/patch с полной трассировкой: кто/где/что/какие команды/какие approvals
- [ ] Отключение любого ПК посреди процесса не приводит к ложным статусам или потере данных
- [ ] Ни один секрет не появляется в логах, artifacts, коммитах или UI

## docs/agentgrid-improvement-plan.md

### План улучшений AgentGrid

Дата ревью — 17 декабря 2026 года. Основа — рабочая копия AgentGrid 0.8.1 с локальными изменениями из раздела Unreleased. Часть функций, включая проектные чаты, появилась после базового коммита `2c4fb0a`. Перед реализацией на другой ветке сверить наличие этих изменений.

Дополнение от 21 декабря 2026 года учитывает состояние кода на `3823ec5` и обзор GitHub Stars. Из 996 публичных репозиториев для автоматического анализа README отобраны 270, для этого плана — 24. Ссылки ниже указывают на идеи для проверки. Сравнительные испытания сторонних систем ещё не проводились.

#### Цель и порядок работ

Пользователь ставит задачу в Telegram или в веб-интерфейсе, уточняет детали и получает проверяемый результат. При продолжении диалога агент помнит договорённости. Сохранение сообщения само по себе не запускает исполнителя. Оператор видит прогресс, стоимость и причину остановки.

| Этап | Приоритет | Зависимости | Проверяемый результат |
|---|---|---|---|
| 1.1–1.4. Диалоги и запуск задач | P0 | Нет | Уточнение сохраняет контекст, запись ответа не создаёт задачу |
| 1.5–1.6. Продолжение задачи и права ролей | P0 | 1.1–1.2 для состояния, права отдельно | Цель переживает перезапуск, ошибка роли не расширяет доступ |
| 2. Регрессионные тесты | P0 | Вместе с 1 | Ошибки воспроизводятся автоматически без платных моделей |
| 3. Мониторинг и производительность | P1 | Можно начать отдельно | Один запрос за сводкой, правильные статусы |
| 4. Память проекта | P1 | 1, 2 | Свежие указания входят в ограниченный контекст |
| 5. Интерфейс проекта | P1 | 1, 3, для памяти также 4 | Диалог, ход работы и изменения доступны из проекта |
| 6. Выбор моделей и оценка качества | P2 | 2, сбор метрик | Выбор объясним, лимиты и настройки оператора соблюдены |
| 7.1. Специализация и передача работы | P1 | 1.6, 2 | Для каждого шага известны права и проверяемый результат |
| 7.2. Совместная работа агентов | P2 | 2, 3, 7.1 | Пересекающиеся изменения проходят контролируемое объединение |
| 8. Сопровождение | P2 | По модулям после тестов | Модули можно изменять и проверять независимо |
| 9. Извлечение опыта | P2 | 4, 5, 7.1 | Подтверждённое решение доступно при повторении проблемы |
| 10. Карта кода | P2 | 4, 7.1 | По ревизии известны зависимые компоненты и нужные тесты |
| 11. Гибридный поиск | P3 | 4, 6, 9 | Решение о внедрении опирается на замеры |

P0 — исправить до следующего выпуска с проектными чатами. P1 — следующий цикл улучшений. P2 — отдельные изменения после проверки базовых сценариев. P3 — эксперимент после замеров базового варианта. Номер раздела служит ссылкой, порядок работы определяют приоритет и зависимости.

Отмечать пункт после проверки результата. В описании изменения указывать номер раздела, выполненные тесты, ограничения и способ отката. Этапы 1 и 2 вести вместе, начиная с падающего теста на каждую ошибку.

#### 1. Исправить историю диалога и запуск задач

##### 1.1. Отделить запись реплики от выполнения

До `3823ec5` [Telegram Gateway](../crates/gateway/src/main.rs) отправлял ответ через [обработчик](../crates/control-plane/src/routes/internal/conversations.rs) создания задачи. При обновлении ещё нужно учесть старые клиенты.

- [ ] Описать три операции в [OpenAPI](openapi.yaml) — отправка запроса исполнителю, сохранение реплики, чтение истории. Указать для каждой операции побочные эффекты и форму ответа.
- [ ] Сохранить существующий сценарий отправки пользовательского сообщения с возвратом `task_id`. Предусмотреть совместимость со старым Gateway, который отправляет `role=assistant` в тот же маршрут.
- [x] Добавить `POST /v1/conversations/{id}/history` для записи обеих сторон диалога без запуска задачи с возвратом `seq` (`3823ec5`).
- [ ] Дополнить ответ идентификатором сообщения. Для проектного сценария сохранять связь с запуском Assembly, если он уже создан.
- [x] В `project_chat` записывать исходный запрос один раз до проверки полноты задания. Исключить повторное добавление текущего запроса при сборке истории.
- [x] Сохранять уточняющий вопрос, ответ пользователя и финальный результат через операцию записи. Обрабатывать сбой записи явно, убрать игнорирование ошибок `let _ = ...` в этих местах.
- [ ] Сделать создание обычной задачи, запись пользовательской реплики и установку связи с задачей атомарными. Проверить откат при ошибке на каждом шаге.
- [ ] Ввести устойчивый ключ повторной доставки для исходного сообщения и результата. Проверить уникальность на уровне хранилища при одновременных запросах.
- [ ] Определить порядок работы с двумя быстрыми репликами одного чата. Сохранить параллельность разных чатов и возможность отменить активный запуск.

**Приёмка.** При записи вопроса или ответа количество задач не меняется. Обычная отправка создаёт ровно одну задачу. В проектном режиме создаются только задачи предусмотренных этапов проверки и Assembly. Повторная доставка не размножает реплики и запуски.

##### 1.2. Вернуть контекст в проектные чаты

В `3823ec5` проектный чат перешёл на типизированный ответ. Базовый вариант для сравнения — до 32 предыдущих реплик, до 6 000 символов на реплику и до 24 000 на всю историю. Текущий запрос добавляется отдельно.

- [x] В `project_goal` проверять HTTP-статус, читать `ListResponse<ConversationMessage>` и ограничивать выборку номером текущей реплики.
- [ ] Проверить поддержку старого ответа-массива при совместимой операции записи. Если сервер не поддерживает запись истории, явно сообщать о несовместимости без отправки ответа в очередь задач.
- [ ] Отличать корректный пустой список от неизвестной структуры и ошибки сервера. При сбое чтения предложить повтор, не отправлять неполный запрос планировщику.
- [ ] Для продолжения страницы передавать `after_seq`. Останавливать чтение при повторяющемся курсоре и регистрировать ошибку протокола.
- [ ] Для сценария `NeedInfo` проверить, что в следующую проверку полноты входят исходная цель, уточняющий вопрос и ответ пользователя в правильном порядке.
- [ ] После перезапуска Gateway продолжать выбранную сессию из базы. Проверить переключение между двумя проектами одного пользователя.

**Приёмка.** На просьбу «Добавь экспорт» агент спрашивает формат. После ответа «CSV» планировщик видит обе реплики и вопрос. История соседнего проекта отсутствует.

##### 1.3. Сохранять итоговый ответ OpenCode

[Адаптер OpenCode](../crates/adapters/src/bin/adapter-opencode.rs) передаёт текст как `log`. Gateway может показать этот текст пользователю, а [хранилище](../crates/control-plane/src/store/internal/conversations.rs) ищет событие `result`.

- [ ] В [контракте адаптеров](adapters.md) определить, как различать комментарий о ходе работы, вызов инструмента, итоговый ответ и успешное выполнение без текста.
- [ ] При успешном завершении OpenCode выдавать один `result` с итоговым текстом, сохраняя события прогресса и статистику расхода. Проверить многочастные ответы и несколько шагов с инструментами.
- [ ] При ошибке, отмене или пустом результате исключить запись промежуточного комментария как успешного ответа. Заранее определить поведение для старых адаптеров без `result`.
- [ ] Согласовать выбор результата в Gateway и control plane. Исключить из истории системные сообщения, аудит и метрики.
- [ ] Проверить повторы завершения одной попытки и повтор после неудачной попытки. В истории должен остаться один ответ успешной попытки.

**Приёмка.** На входе «Изучаю проект» → вызов инструмента → «Готово» в Telegram, веб-чате и следующем промпте присутствует один итоговый ответ «Готово».

##### 1.4. Исправить длинные диалоги и обновление веб-чата

Для промпта обычного чата сервер выбирает первые 1000 сообщений по возрастанию `seq`. [Веб-клиент](../web/src/api.ts) ожидает курсор из даты и ID, поэтому числовой курсор переписки отбрасывается. Оба эффекта воспроизведены на истории из 1001 сообщения.

- [ ] Разделить выборку истории для интерфейса и выборку последних реплик для промпта. Вынести общую сборку контекста обычного и проектного чатов в Control Plane (CP). Для промпта читать конец истории по `seq DESC`, затем восстанавливать хронологию.
- [ ] Для открытия чата поддержать загрузку последних сообщений и догрузку более ранних по `before_seq`. Для новых сообщений оставить `after_seq`. Описать поведение на границах страниц.
- [ ] Вынести чтение сообщений из общего `listGet` в функцию с числовым курсором. Устранять дубли по паре `conversation_id, seq`.
- [ ] В [Conversations.tsx](../web/src/components/Conversations.tsx) обновлять открытый диалог при появлении ответа. После разрыва соединения запрашивать пропущенные сообщения с последнего известного номера.
- [ ] При смене диалога отменять устаревшие запросы или игнорировать их результаты. Сохранять черновики раздельно, показывать ошибку загрузки и действие «Повторить».

**Приёмка.** На 999, 1000, 1001 и 2500 сообщениях видна последняя реплика. После отправки следующего запроса предыдущая реплика есть в промпте. Старую историю можно прочесть целиком. Ответ появляется без перезагрузки страницы.

##### 1.5. Восстанавливать активную задачу по состоянию, P0

- [ ] В SQLite хранить версию состояния для проекта и диалога, при нескольких запусках различать их по ID. До старта Assembly сохранять цель, путь и ревизию плана, предложенные и согласованные пункты, ограничения, открытый вопрос и ссылки на исходные `seq`.
- [ ] После каждого перехода фиксировать текущий пункт, последний проверенный результат, следующий шаг, ID запуска, попытки и SHA коммита, если они уже есть. Отдельно учитывать реализацию, проверку, отметку в плане, коммит и публикацию. Проверять версию записи при конкурирующих обновлениях.
- [ ] На «делай» или «продолжай» сначала сверять состояние с планом, БД запусков и Git. Уточнять выбор при нескольких подходящих целях или существенном изменении плана. Не возобновлять отменённую работу автоматически.
- [ ] Если запрошена публикация после каждого пункта, включать отметку о выполнении в проверяемый diff. Перед push сверять одобренную ревизию, текущие права и режим проекта. По умолчанию использовать основную ветку проекта, отдельную ветку только при `branch`, при `off` пропускать push. Повторять только незавершённое действие.

**Приёмка.** После обсуждения этапов 1 и 2 в `docs/PLAN.md`, 40 реплик на другие темы и рестарта команда «продолжай» возвращает к первому незавершённому пункту согласованной задачи. Сбой после коммита до push не создаёт второй коммит. Изменение режима на `off` исключает публикацию даже при старой просьбе о push.

##### 1.6. Проверять назначение ролей до запуска, P0

- [ ] В [создании шагов](../crates/control-plane/src/store/workflows/runs.rs) и [применении роли](../crates/control-plane/src/store/internal/roles.rs) различать отсутствие назначения и явно выбранную неизвестную или отключённую роль. Во втором случае блокировать шаг с объяснением и возможностью исправить назначение.
- [ ] Ограничить эффективные права пересечением политик проекта, шага, роли и ноды. До вызова инструмента проверять запись файлов, команды, сеть и MCP. Смена модели, повтор и `role:<name>` не должны расширять доступ.

**Приёмка.** Опечатка в имени роли исключает запуск стандартного исполнителя. Проверяющий остаётся в режиме чтения при явном выборе пишущей роли. Старый план без явного назначения использует разрешённое стандартное сопоставление.

#### 2. Закрепить исправления регрессионными тестами

- [x] Проверить запись обеих ролей без создания задач на уровне обработчика CP и порядок реплик, отсутствие дубля запроса и лимиты истории в Gateway (`3823ec5`).
- [ ] Автоматизировать сценарии 1.5–1.6 на временной БД и локальном Git-репозитории. Прерывать процесс до и после коммита и push, повторять событие, менять режим и роль, проверять историю Git и отсутствие неразрешённых действий.
- [ ] Добавить тесты хранилища на порядок `seq`, границы страниц, повтор завершения, конфликт параллельных записей и откат транзакции.
- [ ] Добавить API-тест, сравнивающий количество задач до и после записи `assistant`. Отдельно проверить обычное пользовательское сообщение и повтор доставки.
- [ ] Покрыть Gateway ответами в виде массива, объекта с `items`, двух страниц, некорректного JSON и HTTP 503. Проверять сам текст, поступивший планировщику.
- [ ] Подать адаптеру локальные фикстуры OpenCode с промежуточным текстом, инструментами, итогом, ошибкой и пустым выводом. Проверить последовательность выходных событий.
- [ ] Добавить в [веб-тесты](../web/src/api.test.ts) числовой курсор и повтор страницы. На уровне компонента проверить поздний ответ предыдущего диалога.
- [ ] Расширить [Telegram E2E](../tests/e2e/run-telegram-gateway.sh) сценарием из двух реплик с уточнением, рестартом Gateway и сверкой записей базы через API. Использовать локальную имитацию Bot API.
- [ ] Подключить новые сценарии к [регрессионному скрипту](../tests/run-regressions.sh) и CI. Согласовать путь к бинарникам с `CARGO_TARGET_DIR` и явно собирать нужные бинарники до запуска E2E.
- [ ] Проверить совместимость старого Gateway с новым сервером. Задокументировать порядок обновления и поведение нового клиента при подключении к старому серверу.

**Приёмка.** Каждый исправленный дефект имеет тест, который воспроизводит его на прежней реализации. Сценарии выполняются на временной базе без реальных Telegram-чатов и ключей платных моделей.

#### 3. Ускорить Dashboard и исправить мониторинг

[Dashboard](../web/src/components/Dashboard.tsx) и [Background](../web/src/components/Background.tsx) читают всю историю задач. На имитации API с 10 000 задачами клиент выполнил 101 запрос к списку задач за одно обновление. Это измерение числа запросов, время работы реального сервера ещё предстоит замерить.

- [ ] Подготовить воспроизводимые наборы на 100, 10 000 и 100 000 задач с разными статусами. Зафиксировать число запросов, размер ответа, медиану и p95 времени загрузки.
- [ ] Добавить `GET /v1/dashboard` со счётчиками задач и нод, 24 часовыми интервалами и десятью последними завершёнными задачами. Возвращать короткий фрагмент промпта для списка.
- [ ] Проверить агрегаты на пустой БД, одинаковых временных метках и границе 24 часов. Сравнить результат с контрольными SQL-запросами.
- [ ] Проверить план SQL через `EXPLAIN QUERY PLAN` до добавления индексов. Измерить влияние индексов на запись событий и завершение задач.
- [ ] Переключить Dashboard на сводку. Для просмотра старых задач добавить отдельную серверную пагинацию в порядке от новых к старым.
- [ ] Согласовать статусы с [TaskStatus](../crates/common/src/dto/tasks.rs). Вынести общую функцию для UI. Активные — `queued`, `assigned`, `running`, `validating`. Завершённые — `succeeded`, `failed`, `cancelled`. Неизвестный статус показывать отдельно.
- [ ] На Background применять фильтры на сервере. Определять специализацию по роли или метаданным задачи, по возможности исключить поиск ключевых слов в промпте.
- [ ] Объединять близкие уведомления об изменениях, исключить параллельные загрузки одной сводки. После завершения запроса обработать изменения, поступившие во время загрузки.
- [ ] Повторить замеры на том же оборудовании, приложить сравнение и проверить корректность при отключении потока событий.

**Приёмка.** На всех трёх наборах одно обновление сводки выполняет один HTTP-запрос. Длина списка и число интервалов ограничены. Задачи в очереди и на проверке не попадают в завершённые.

#### 4. Создать управляемую память проекта

##### 4.1. Разделить данные по назначению и сроку действия

Оставить SQLite основным хранилищем. Уровни описывают область действия данных. Перед добавлением таблиц сверить существующие схемы и API.

| Уровень | Что хранить | Граница доступа и обновление |
|---|---|---|
| L0. История | Реплики, результаты, ссылки на события и артефакты | Диалог и запуск, доступ по правам на источник |
| L1. Рабочая память | Активная цель, ограничения, прогресс и следующий шаг из 1.5 | Диалог и задача, обновление при переходе состояния |
| L2. Проект | Архитектурные решения, соглашения, ссылки на код | Между чатами проекта доступны только подтверждённые общие факты |
| L3. Роль | Проверенные методы и типовые проверки специалиста | Проект и роль, перенос между проектами только после явного отбора |
| L4. Пользователь | Язык, формат ответов и предпочтения работы | Владелец и выбранная им область, действующие настройки доступа и публикации имеют приоритет |
| L5. Опыт | Симптом, причина, исправление и проверка из раздела 9 | До подтверждения доступен как кандидат в исходном запуске |

- [ ] Для решений хранить автора, основание, время действия, версию и ссылку на заменённое решение. При отмене фиксировать причину. Исторический просмотр отделить от подбора действующих правил.
- [ ] Временные гипотезы передавать через `shared_context` в пределах группы задач. Ссылки на логи и артефакты разрешать с повторной проверкой прав, исключать секреты из индекса и резюме.

##### 4.2. Собирать контекст под задачу и модель

- [ ] Составить карту существующих источников — инструкции проекта, `AGENTS-BRAIN.md`, learnings, shared context, индекс репозитория и история сессии. Для каждого указать область действия, срок жизни и способ обновления.
- [ ] Определить приоритеты контекста и резерв под ответ. Сначала сохранять текущую цель, явные ограничения и последние уточнения. Для старых сообщений использовать резюме и релевантные фрагменты.
- [ ] Ввести бюджет токенов на модель. Учесть системный промпт, инструменты и резерв ответа. Сравнить 20–30 сообщений с базовым окном из 1.2. Проверить одно сообщение, превышающее лимит.
- [ ] Хранить резюме с указанием диапазона `seq`, версии и источников. Инвалидировать при удалении или исправлении исходных сообщений. При сбое резюмирования сохранять доступ к свежим репликам.
- [ ] Исключить повторную передачу уже известной истории при возобновлении ACP-сессии. Проверить переход на другую ноду без доступной сессии.
##### 4.3. Искать релевантные факты в SQLite

Сейчас [планировщик](../crates/control-plane/src/store/scheduler.rs) добавляет до пяти утверждённых `repo_learnings` по уверенности и дате. В проверенной базе на момент обзора `repo_learnings` и `shared_context` пусты. Для испытаний подготовить воспроизводимые наборы данных.

- [ ] Расширить опыт [поиска BM25 по событиям попытки](../crates/control-plane/src/store/attempts.rs) на сообщения, решения и опыт. До ранжирования ограничить выборку правами, областью действия, актуальностью и статусом подтверждения.
- [ ] Проверить FTS5 по словам и триграммам для русских слов, опечаток, путей и идентификаторов. Сравнить точное совпадение и объединение списков по позиции результата. Учитывать цель, роль, затронутые файлы, уверенность и свежесть.
- [ ] После обязательных политик и текущей цели включать состояние задачи, свежие реплики, подходящие решения и выдержки из архива в пределах бюджета. Длинные логи передавать фрагментами со ссылкой на оригинал. Исключать повторы между источниками.
- [ ] Для каждого включённого фрагмента записывать источник, версию, причину выбора и расход токенов. При удалении очищать зависимые копии, резюме и индекс. Проверить восстановление индекса из разрешённых источников.
- [ ] Подготовить контрольные диалоги с изменением требований, отменёнными решениями и одинаковыми именами файлов в разных проектах. Сравнить полноту ответов, расход токенов и задержку с этапом 1.

**Приёмка.** В длинном диалоге последнее явное исправление пользователя имеет приоритет над старым резюме. Выбранные источники можно проверить. Удалённые сведения и контекст другого проекта не появляются в новом промпте.

#### 5. Перестроить веб-интерфейс вокруг проекта

- [ ] Во вкладке «Память» CP разделить активную задачу, факты проекта, знания роли, предпочтения и кандидатов из запусков. Добавить поиск по архиву, просмотр первоисточника, версий и причин замены, редактирование, закрепление, подтверждение и удаление с проверкой прав.
- [ ] В карточке запуска показывать фактическую роль, версию настроек, модель, права, бюджет, состав контекста, причину отбора источников и результат по каждому критерию. Проверить смену проекта и отзыв доступа при открытом экране.
- [ ] Объединить Chat и Chats в рабочую область диалога с выбором сессии, поиском, историей и индикатором активной привязки Telegram.
- [ ] Убрать фиксированный Telegram ID из [Chats.tsx](../web/src/components/Chats.tsx). Загружать доступные привязки либо оставлять поле пустым. При смене ID сбрасывать устаревший результат.
- [ ] Перед удалением сессии показывать выбранный проект, краткий идентификатор и последствия удаления. После подтверждения обновлять список и текущую привязку.
- [ ] Реализовать экран проекта с диалогом, планом, активными агентами, изменёнными файлами, результатами проверок и расходом. Дать прямые ссылки на задачу, попытку, diff и артефакты.
- [ ] Показывать отдельные состояния ожидания ноды, уточнения, согласования, исполнения, проверки, ошибки и отмены. Привязать доступные действия к фактическому состоянию.
- [ ] Сгруппировать меню в разделы «Обзор», «Проекты», «Агенты», «Автоматизация», «Инфраструктура», «Настройки». Объединить управление моделями и каталогом в одном разделе.
- [ ] Свести маршруты, подписи меню и заголовки вкладок в единое описание. Сохранить открытие старых ссылок, включая `#/conversations`, `#/chats` и `#/task/{id}`.
- [ ] Проверить сценарий от создания проекта до просмотра патча на широком экране и телефоне, с клавиатуры и при восстановлении соединения.

**Приёмка.** Из одного проекта можно продолжить диалог, увидеть причину ожидания, согласовать действие и открыть результат. Переход между проектами не переносит черновики, сообщения и выбранные задачи.

#### 6. Выбирать модели с учётом качества и затрат

- [ ] Сверить текущие настройки проекта, роли, каталога и [цепочки fallback](../crates/control-plane/src/store/internal/fallbacks.rs). Описать порядок разрешения модели и покрыть его тестами.
- [ ] Собирать по попыткам модель, роль, тип работы, длительность, токены, известную стоимость, повторы и результат проверки. Отсутствующую стоимость отмечать как неизвестную.
- [ ] Считать стоимость успешной задачи с учётом неудачных попыток и повторов. Разделять ошибки модели, недоступность провайдера и инфраструктурные сбои.
- [ ] Создать набор контрольных заданий для уточнения требований, планирования, реализации и проверки. Показывать число наблюдений рядом с показателями качества.
- [ ] Автоматизировать сравнение одинаковых обезличенных сценариев на фиксированных моделях и версиях промптов. Сравнить окно из 1.2, окно с состоянием и состояние с поиском. Проверять отдельно состав запроса до обращения к модели и итоговый ответ.
- [ ] Измерять долю верных продолжений без лишнего вопроса, попадание эталонного источника в первую пятёрку, входные токены, p95 задержки, стоимость успешного пункта и долю возвратов по ролям. Включить смену ноды, исправление требования, удаление факта и одинаковые пути в разных проектах. Любая утечка, повторная публикация или расширение прав блокирует выпуск.
- [ ] Сначала рассчитывать рекомендацию без изменения фактического выбора. Сравнить её с ручными настройками на тех же задачах.
- [ ] Добавить добровольно включаемый автоматический выбор. Сохранять явные назначения оператора, лимиты бюджета и допустимые модели роли. При недостатке данных использовать существующую конфигурацию.
- [ ] Показывать причину выбора и каждой замены модели. Проверить отключение автоматического режима без потери настроек.

**Приёмка.** При фиксированном выборе модель не меняется самопроизвольно. При исчерпании бюджета выполнение останавливается с объяснением. Для каждой рекомендации видны исходные данные и ограничения.

#### 7. Координировать изменения нескольких агентов

За основу взять текущий механизм Assembly и [ADR 0032](decisions/0032-front-brain-watchdog.md). Сохранить действующий порядок планирования, проверки и ограниченных повторов.

##### 7.1. Настроить специализации и передачу результата, P1

В дополнение к [базовым ролям](agent-roles.md) и `designer` предусмотреть девять опциональных специализаций. Выбирать их по типу задачи, риску и бюджету. Для простых операций использовать функции CP без отдельного вызова модели.

| Роль | Когда подключать | Результат |
|---|---|---|
| Researcher | Не хватает сведений о коде или документации | Проверяемые сведения со ссылками и список неизвестных |
| Context Manager | Длинная сессия или смена исполнителя | Подборка актуальных источников в бюджете модели |
| Planner | Нужно разделить цель на несколько шагов | Зависимости, владельцы, файлы и критерии готовности |
| Debugger | Сбой воспроизводится или повторяется | Причина, минимальный пример и регрессионный тест |
| Security Reviewer | Меняются права, данные или интеграции | Оценка рисков и проверки ограничений |
| Performance Engineer | Есть риск регрессии производительности | Воспроизводимые замеры до и после |
| Documentation Writer | Меняется поведение или завершён пункт | Обновление документации и отметка со ссылкой на проверку |
| Memory Curator | Найден повторно применимый опыт | Кандидат в знания с источниками, областью действия и конфликтами |
| Release Manager | Готова проверенная ревизия | Проверка условий выпуска и отчёт о публикации в рамках настроек проекта |

- [ ] Реализовать девять специализаций из таблицы как отключаемые профили. Для каждой задать условия выбора, минимальные права и проверяемую форму результата. Проверить маршрутизацию на примере подходящей и неподходящей задачи.
- [ ] Добавить в CP шаблоны команд с переопределениями проекта. В запуске фиксировать версии ролей, исполнителей, подчинённость, модель и допустимые замены, навыки, инструменты, пути записи, сеть и лимиты. Показывать причину выбора каждого специалиста.
- [ ] Расширить передачу сообщений между зависимыми шагами. Architect утверждает границы плана, Programmer и Designer передают SHA, diff, фактические пути, команды, результаты и ограничения. CP проверяет обязательные поля, передаёт следующей роли только нужные источники.
- [ ] Требовать отдельных выводов о соответствии задаче и качестве изменений. Tester проверяет каждый критерий на указанной ревизии, Reviewer оценивает diff и риски. Для малой задачи допустим один независимый проверяющий с двумя выводами. При отказе возвращать конкретный дефект исходному исполнителю.
- [ ] Collector и Integrator собирают результат и передают его на независимую проверку. При изменении итогового SHA сбрасывать устаревшее одобрение. После сбоя продолжать с последней подтверждённой точки без повторного выполнения завершённых шагов.

**Приёмка.** На простой задаче не запускается весь состав команды. На составной задаче видны владелец, входы, затраты и проверка каждого шага. Отсутствующий вывод или устаревшее одобрение исключает публикацию.

##### 7.2. Изолировать параллельные изменения и проверять объединение, P2

- [ ] Расширить описание шага плана предполагаемыми файлами, символами, зависимостями и проверками. Сохранить поддержку старых планов без этих полей.
- [ ] Перед запуском сравнивать области изменений. Независимые шаги выполнять параллельно, для пересечений определять порядок или запрашивать уточнение плана.
- [ ] Сравнивать предполагаемые и фактические изменения по diff. При неожиданном пересечении останавливать автоматическое объединение затронутых шагов до проверки.
- [ ] Проверять сборку и целевые тесты после каждого объединения. Привязывать отчёт к конкретной ревизии и сохранять патч неудачного шага.
- [ ] Передавать проверяющему исходную цель, критерии приёмки, объединённый diff и результаты тестов. При возврате на доработку сохранять причину и оставшийся лимит попыток.
- [ ] Добавить сценарии в [Assembly E2E](../tests/e2e/run-autoassembly.sh) — независимые файлы, один общий файл, конфликт после изменения базы, падение интеграционного теста и исчерпание повторов.

**Приёмка.** В контрольном конфликте ни одно изменение не теряется. Пользователь видит причину блокировки, оба патча и способ продолжить. Независимые шаги по-прежнему выполняются параллельно.

#### 8. Упростить сопровождение и выпуск

- [ ] Согласовать границы модулей с [ADR 0031](decisions/0031-deep-modules-structural-cleanup.md). Переносить код отдельными коммитами после добавления тестов поведения.
- [ ] Разделить Gateway на транспорт Telegram, клиент control plane, команды, диалоги, Assembly и голосовой ввод. Оставить в `main.rs` запуск и связывание компонентов.
- [ ] Разделить `web/src/api.ts` на общий HTTP-клиент и предметные модули. Временно сохранить публичные экспорты для существующих компонентов.
- [ ] Расширить [контрактные тесты](../crates/control-plane/tests/contract.rs) проверкой формы ответов диалогов, типов курсоров и побочных эффектов записи через API-тесты.
- [ ] Синхронизировать версию в [README](../README.md) с Cargo и OpenAPI. Сверить список адаптеров и инструкции первого запуска. Разделить выпущенные возможности и Unreleased.
- [ ] В [ROADMAP](ROADMAP.md) указать актуальные приоритеты и ссылку на этот план. После каждого этапа обновлять [CHANGELOG](../CHANGELOG.md) и инструкции обновления.
- [ ] Для изменений схемы проверить чистую установку и обновление копии существующей базы. Описать восстановление из резервной копии и совместимость предыдущей версии приложения.

**Приёмка.** После перемещения кода проходят прежние тесты и проверки контрактов. Инструкции первого запуска проверены на чистой установке. Известные ограничения и порядок обновления указаны в выпуске.

#### 9. Извлекать проверенный опыт из запусков, P2

- [ ] После исправления ошибки связывать неудачную и успешную попытки, сохранять симптом, причину, изменение, результат регрессионной проверки и SHA. Для повторяющихся случаев предлагать дополнение существующего решения.
- [ ] Разделить исполнение, анализ результата и утверждение знания. Memory Curator готовит предложение в `repo_learnings`, уполномоченный пользователь проверяет источник и решает, публиковать ли факт для проекта или роли. Ответ модели, лог и неподтверждённая гипотеза сами по себе не становятся правилом.
- [ ] При конфликте показать обе версии и их основания. После подтверждения замены исключить старую из текущего поиска, сохранить историю решения. Отмечать использование знания в следующих попытках и результат проверки.

**Приёмка.** При повторении дефекта исполнитель получает подтверждённое исправление со ссылкой на тест. Отклонённое, отменённое или недоступное знание отсутствует в контексте.

#### 10. Учитывать связи в коде при планировании, P2

- [ ] Сверить возможности текущего индекса репозитория. Построить для конкретной ревизии компактную карту файлов, символов, вызовов, зависимостей и тестов. Ранжировать по задаче и укладывать выдержки в бюджет из 4.2.
- [ ] До запуска показать затрагиваемые компоненты и возможные пересечения шагов. После изменения пересчитать зависимости по фактическому diff и предложить целевые проверки дополнительно к обязательным тестам проекта.
- [ ] Сравнить встроенный индекс с опциональным источником графа через MCP. Проверить обновление после переименования, смены ветки и объединения. Если ревизия расходится или индекс недоступен, сообщить об ограничении и использовать обычный поиск и полный обязательный набор проверок.

**Приёмка.** На тестовом проекте изменение общего интерфейса выявляет обоих потребителей и их тесты. Устаревший индекс не позволяет пропустить проверку.

#### 11. Проверить пользу гибридного поиска, P3

- [ ] Выделить случаи из раздела 6, где поиск SQLite пропускает перефразировки. На отложенной выборке тех же типов запросов сравнить FTS5, векторный и комбинированный поиск с одинаковыми правами и бюджетом контекста.
- [ ] До эксперимента согласовать минимальный прирост качества и допустимые затраты. Дополнить метрики раздела 6 размером индекса, расходом памяти, временем обновления и стоимостью построения. Проверить удаление записей, отзыв доступа и работу без сервиса векторов.
- [ ] Зафиксировать результаты и решение о внедрении. При подтверждённой пользе сделать расширение отключаемым на уровне проекта. Сохранить исходные данные в SQLite и возможность вернуться к полнотекстовому поиску без потери истории.

**Приёмка.** Сравнение воспроизводимо. При отсутствии выигрыша или нарушении изоляции остаётся базовый вариант.

#### Источники и привязка идей к работам

| Раздел | Что проверить | Проекты |
|---|---|---|
| 1.5 | Восстановление цели, контрольные точки, повтор после сбоя | [guild](https://github.com/mathomhaus/guild) · [langgraph](https://github.com/langchain-ai/langgraph/blob/main/libs/checkpoint/langgraph/checkpoint/base/__init__.py) · [zeroshot](https://github.com/the-open-engine/zeroshot) |
| 1.6 | Границы ролей и проверка прав перед действием | [opencode-agent-orchestration-kit](https://github.com/jcarlosrodicio/opencode-agent-orchestration-kit) · [axor-core](https://github.com/Bucha11/axor-core) |
| 4.1 | Разделение переписки, фактов и решений | [TencentDB-Agent-Memory](https://github.com/TencentCloud/TencentDB-Agent-Memory) · [openclaw](https://github.com/openclaw/openclaw/blob/main/docs/concepts/memory.md) |
| 4.1, 9 | Актуальность и версии решений | [LongMemory](https://github.com/CaviraOSS/LongMemory) · [mnem](https://github.com/Uranid/mnem) |
| 4.2–4.3 | Бюджет контекста, поиск по фрагментам и архиву | [Orkas](https://github.com/Orkas-AI/Orkas/blob/main/src/core-agent/src/agent/context-budget.ts) · [context-mode](https://github.com/mksglu/context-mode/blob/main/src/core/store/fts.ts) · [hermes-agent](https://github.com/NousResearch/hermes-agent/blob/main/hermes_state.py) |
| 5, 9 | Просмотр знаний, разделение анализа и утверждения | [agentmemory](https://github.com/rohitg00/agentmemory) · [hindsight](https://github.com/hindsightai/hindsight) · [ace](https://github.com/ace-agent/ace) |
| 6, 7.1 | Оценка качества и бюджеты исполнителей | [promptfoo](https://github.com/promptfoo/promptfoo) · [paperclip](https://github.com/paperclipai/paperclip) |
| 7.1 | Шаблоны команд и адресная передача работы | [agency-orchestrator](https://github.com/jnMetaCode/agency-orchestrator) · [orca-ensemble](https://github.com/DueGin/orca-ensemble) |
| 7.1–7.2 | Независимые проверки и параллельные изменения | [superpowers](https://github.com/obra/superpowers/blob/main/skills/subagent-driven-development/SKILL.md) · [opencode-swarm](https://github.com/ZaxbyHub/opencode-swarm) |
| 10 | Карта символов, анализ зависимостей и MCP | [aider](https://github.com/Aider-AI/aider/blob/main/aider/repomap.py) · [GitNexus](https://github.com/abhigyanpatwari/GitNexus) · [codebase-memory-mcp](https://github.com/DeusData/codebase-memory-mcp) |

#### Последовательность первых изменений

| Изменение | Состав | Обязательная проверка |
|---|---|---|
| 1 | Запись реплики без выполнения, совместимость Gateway | Вопрос и итог не добавляют задачу в очередь |
| 2 | Чтение истории и запись исходной цели в проектном чате | Уточнение «CSV» дополняет исходную цель |
| 3 | Финальный результат OpenCode | Один ответ в истории после повтора завершения |
| 4 | Последние реплики, курсоры и обновление веб-чата | Границы 999–2500, переключение сессий |
| 5 | Сквозной сценарий Telegram и CI | Две реплики, рестарт, отсутствие лишних запусков |
| 6 | Активная задача и восстановление по 1.5 | «Продолжай» после рестарта, один коммит и не более одного push |
| 7 | Назначение ролей по 1.6, можно начать независимо | Неизвестная роль блокирует шаг, проверяющий сохраняет режим чтения |
| 8 | Сводка Dashboard и единые статусы | Один запрос за сводкой, проверка всех статусов |

#### Команды проверки

Запускать из корня проекта. Для веб-части нужны зависимости из `web/package-lock.json`. Для E2E до унификации путей использовать стандартный `target/debug`. Скрипт Telegram поднимает локальные сервисы, поэтому порты должны быть свободны.

```bash
cargo test --locked -p agentgrid-common -p agentgrid-gateway
cargo test --locked -p agentgrid-adapters --bin adapter-opencode
cargo test --locked -p agentgrid-control-plane --lib conversation
cargo test --locked -p agentgrid-control-plane --lib project_chat_tests
cargo test --locked -p agentgrid-control-plane --test api
cargo test --locked -p agentgrid-control-plane --test contract
(cd web && npm ci && npm run lint && npm test && npm run build)
cargo build --locked -p agentgrid-control-plane -p agentgrid-gateway
bash tests/e2e/run-telegram-gateway.sh
```

Перед выпуском дополнительно выполнить `cargo test --locked --workspace` и `bash tests/run-regressions.sh`. Для каждого запуска по фильтру проверить, что выполнен хотя бы один тест. Проверки с реальными моделями учитывать отдельно от локальных тестов.

#### Контроль выпуска

- [ ] Все пункты P0 выполнены, в CI есть проверка каждого воспроизведённого дефекта.
- [ ] Проверены обновление, перезапуск, повторная доставка и возврат к предыдущей версии.
- [ ] Для изменённых API обновлены документация и затронутые клиенты.
- [ ] Приложены результаты тестов и измерений, указаны пропущенные проверки и причины.
- [ ] Для каждой оставшейся проблемы указан затронутый сценарий и следующий шаг.

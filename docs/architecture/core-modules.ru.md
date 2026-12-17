# Модули ядра (`crates/syncup-core`)

[English](core-modules.md) | Русский

Крейт `syncup-core` реализует независимое от формата поэтапное ядро слияния по спецификации из [engine.ru.md](engine.ru.md), [contracts.ru.md](contracts.ru.md), [ADR-001](../adr/001-format-agnostic-staged-merge-engine.ru.md) и [ADR-002](../adr/002-external-operations-and-trusted-registry.ru.md).

## Архитектура и паттерны

Ядро спроектировано по принципам Clean Architecture и SOLID — доменная логика и планирование L1-L5 отделены от ввода-вывода и внешнего процесса `git`:

- `ports` — Dependency Inversion и Interface Segregation: координаторы (`Engine`, `Planner`, `RunSaga`) зависят только от узких трейтов (`GitWorkspace`, `PlanStore`, `StageSlicer`, `SymbolIndexProvider`), без привязки к конкретной ФС или CLI `git`.
- `planner::PlanFragmentBuilder` и `executor::EngineBuilder` — паттерн Builder, отделяющий сборку фрагментов плана и конфигурацию `Engine` от запуска стадий.
- `strategy::MergeStrategy` — паттерн Strategy, инкапсулирующий правила W3-слияния по каждому `MergeMode` в расширяемом реестре `StrategyRegistry`.
- `saga::RunSaga` — паттерн Saga, управляющий журналом состояния на ветке (`RunStateDiagram`), переходами при паузе/продолжении и очисткой после завершения.

## Базовые модули и планировщик

### `error` (`src/error.rs`)
Описывает типизированные ошибки ядра (`CoreError`): безопасность путей (`InvalidPath`, `PathEscape`), нарушения инвариантов планирования L1-L5 (`DuplicateScope`, `NonNestedOverlap`, `UnclassifiedPaths`, `CycleDetected`, `InvalidSlicer`), реестр операций (`UntrustedOperation`), конечный автомат (`InvalidStateTransition`), журнал/Git/транзакции/диагностику (`Diagnostics`) и отказы операций (`OperationFailed`).

### `path_safety` (`src/path_safety.rs`)
Защищает операции с ФС и вызовы внешних команд от traversal и подмены флагов:
- `normalize_rel_path`: нормализует `\` в `/`, отклоняет пустые пути, `.`/`..`, абсолютные UNIX-пути, диски Windows (`C:\`), UNC и управляющие символы включая NUL.
- `validate_cli_path`: дополнительно запрещает ведущий `-`, чтобы имя файла не воспринималось внешними утилитами как CLI-флаг.
- `ensure_inside_root`: проверяет выходной путь с учётом существующих симлинков внутри корня.

### `policy` (`src/policy.rs`)
Реализует полурешётку политик (`FilePolicy`) и встроенные классы файлов (`FileClass`):
- `FilePolicy`: объединяет `impact` (`None < Subtree < Repo`), `stage` (`Absorbed < Anchor < SelfStage`), `merge` (`Auto < Structural < Generated < PreserveUser < ManualOnly`), `gate` (`||`), `allow_force` (`&&`), `priority: Option<i32>` (`join_priority`: неуказанный `None` уступает явному числу, из двух чисел побеждает большее — более ранний этап; в слое L4.3 `None` считается `0`) и `adapt_on_manual` (`&&`).
- `FileClass::from_preset_name`: распознаёт 6 классов (`composable`, `structural-aggregator`, `cascading`, `mergeable`, `atomic`, `opaque`); любой неизвестный пресет безопасно деградирует к `Opaque`.

### `snapshot` (`src/snapshot.rs`)
Отвечает за снимки содержимого и вычисление диффов без привязки к синтаксису языков:
- `FileContent`: разделяет UTF-8 текст `Text { text, bom, crlf }` (внутри нормализуется к `\n` с сохранением флагов BOM и CRLF) и `Binary(Vec<u8>)` (при наличии NUL-байтов или невалидного UTF-8).
- `Snapshots`: строит множество изменённых путей между `base` и `target`, классифицирует `DiffKind::{Add, Update, Delete}` и определяет трёхсторонние коллизии.
- `load_from_directory` / `SnapshotSource` / `diff_indices` (`IndexDelta`): читает дерево каталога (игнорируя `.git` и `.syncup`) и вычисляет перемещения/удаления символов для мягких рёбер L4.1.

### `ops` (`src/ops.rs`)
Реализует реестр доверенных хостовых операций из ADR-002:
- `Phase::{Preflight, PreMerge, BesideMerge, Regenerate, Adapt, Gate, Compensate}`
- `OpContext`, `OpStatus`, `OpOutcome`, трейт `TrustedOp` (с адаптером `FnOp`) и `TrustedRegistry`. Плагины объявляют только строковые имена операций; выполнение разрешено лишь для заранее зарегистрированных обработчиков.

### `ports` (`src/ports.rs`)
Содержит порты инверсии зависимостей и стандартные реализации:
- `GitWorkspace`
- `PlanStore`
- `StageSlicer` (`ByLevelsSlicer`, `PerNodeSlicer`, `FnSlicer`)
- `SymbolIndexProvider` (`NoopIndexProvider`, `FnIndexProvider`)

### `planner` (`src/planner.rs`)
Реализует конвейер построения плана L1-L5 в памяти:
- `PlanFragment` и `PlanFragmentBuilder` для деклараций от доменных плагинов.
- `Planner::merge_fragments`: валидирует относительные пути, проверяет строгую ламинарность узлов (`DuplicateScope`, `NonNestedOverlap`) и полноту покрытия диффа C1 (`UnclassifiedPaths`). Объединяет объявленные политики через `join_declared` (без затирания `adapt_on_manual: true` дефолтом неуказанного узла) и протягивает транзитивные жёсткие зависимости сквозь неизменённые промежуточные узлы. Добавляет мягкие рёбра L4 (переносы, затем `Subtree`/`Repo`, затем `priority` L4.3) без создания циклов с предупреждениями и проверяет жёсткие циклы (`CycleDetected`).
- `Planner::validate_and_build`: проверяет разбиение от `StageSlicer` (непустые стадии, точное покрытие активных узлов, изоляция `stage = self`, топологический порядок — `InvalidSlicer`), наличие всех операций в `TrustedRegistry` (`UntrustedOperation`) и ставит `gate = true` на финальную стадию.

## Файловые транзакции и стратегии слияния

### `tx` (`src/tx.rs`)
Реализует `FileTransaction` по схеме stage-and-swap:
- Накапливает `write(rel_path, bytes)`, `delete(rel_path)` и `guard(rel_path)` с обязательной проверкой через `ensure_inside_root`.
- Записывает новые данные во временные `*.syncup-new`, переносит заменяемые/удаляемые файлы в `*.syncup-old`, копирует существующие guarded-файлы и фиксирует отсутствовавшие guarded-пути (`existed = false`), чтобы удалить даже вновь созданные внутри `commit(|| ...)` файлы при отказе.
- При ошибке откатывает все замены в обратном порядке; при успехе удаляет `*.syncup-old` и очищает опустевшие родительские каталоги.

### `strategy` (`src/strategy.rs`)
Инкапсулирует правила W3-слияния за трейтом `MergeStrategy::apply(&MergeInput) -> Result<MergeDecision, CoreError>`:
- `PreserveUserStrategy`: сохраняет локальный файл и намеренное локальное удаление, добавляя только новые файлы (`base = None, current = None`).
- `GeneratedStrategy`: перезаписывает файл точным содержимым `target` (или удаляет при отсутствии в `target`) без конфликтов.
- `ManualOnlyStrategy`: не трогает файл на диске в W3 и выставляет `held = true` при `target != base && current != target` для последующей проверки W6 `adaptOnManual`.
- `AutoThreeWayStrategy`: покрывает `Add`, `Both Added`, `Delete`, `Modify/Delete`, `Delete/Modify`, бинарные коллизии, fast-forward и трёхстороннее текстовое слияние `git merge-file --zdiff3` с учётом `force && policy.allow_force`.
- `StructuralStrategy` и `StrategyRegistry`: делегирует резервное текстовое или бинарное слияние в `AutoThreeWayStrategy` и позволяет расширять `MergeMode` пользовательскими стратегиями по Open/Closed.

## Журнал, работа с Git, сага и исполнитель W1-W8

### `journal` (`src/journal.rs`)
Хранит состояние по веткам и проверяет переходы конечного автомата:
- `RunState` и `RunStateDiagram`: разделяет внутренние переходы (`from_outside = false`) и переходы по `--continue` (`from_outside = true`). Выход из `Conflicted(W6)` ведёт строго в `Checking` (W7), не возвращаясь в `Adapting` (W6), что исключает зацикливание.
- `ResolvedInput`: фиксирует источники снимков как `Directory(abs_path)`, `GitCommit(sha)` (текущий репо) или `ExternalGitCommit { repo, sha }` (внешний репо) и проверяет их доступность перед `--continue`.
- `FileJournalStore` (реализация `PlanStore`): сохраняет журнал в `.syncup/plans/<branch-slug>.<hash4>.json` (`JOURNAL_SCHEMA_VERSION = 1`), добавляет `.syncup/` в `<git_dir>/info/exclude`, сверяет ветку и версию схемы и записывает файл атомарно.

### `saga` (`src/saga.rs`)
Координирует жизненный цикл запуска в `RunSaga` поверх `PlanStore`:
- Требует старта из `RunState::Merging`, валидирует переходы с сохранением диагностики, очищает временные поля стадии (`conflicts`, `held`, `paused_head`, `last_diagnostic`) в `advance_after_commit` и удаляет журнал после коммита последней стадии.

### `git` (`src/git.rs`)
Реализует `GitWorkspace` в `GitRepo` через прямые вызовы `Command::new("git")` (без `sh -c`):
- Выполняет `git merge-file --zdiff3` на LF-нормализованных временных файлах с восстановлением UTF-8 BOM и CRLF исходного `current`.
- Записывает стадии конфликта индекса (`1=base`, `2=ours`, `3=theirs`) через `git update-index --index-info` и формирует синтетический целевой коммит (`ORIG_HEAD`, `MERGE_HEAD`, `MERGE_MODE`, `MERGE_MSG`) для штатной работы IDE и `git status`.
- Коммитит стадию через низкоуровневый plumbing с запасной идентичностью, сохраняет `MERGE_HEAD` вторым родителем при наличии, очищает merge-метаданные и пропускает пустой коммит, если дерево совпадает с `HEAD^{tree}`.

### `executor` (`src/executor.rs`)
Соединяет порты через `EngineBuilder` и запускает конвейер W1-W8 в `Engine`:
- `plan`: строит план L1-L5 в памяти без записи на диск и в Git.
- `apply`: проверяет чистое дерево и активную ветку, сохраняет `StoredPlan` и ведёт стадии через W1 (`Preflight`), W2 (`PreMerge` на временной копии `pre_merge_temp_dir`) и W3 (стратегии слияния + `BesideMerge` внутри `FileTransaction`). Далее выполняются W5 (`Regenerate`), W6 (`Adapt` с изолированным `proposal_dir` для проверки `adaptOnManual` по удержанным ручным файлам) и W7 (строгая проверка всех `Gate` + `commit_stage`). На красном гейте W8 запускает ограниченные раунды `Compensate` под общей `FileTransaction` по всему репозиторию с полным откатом при неудаче и переходом в `PausedOnGate` с `paused_head`.
- `continue_run`, `status`, `abort`: возобновляют выполнение после разрешения конфликтов или коммита разработчика, возвращают сводку состояния и индекса и сбрасывают незавершённый merge вместе с журналом.

### `diagnostics` (`src/diagnostics.rs`)
Структурированное диагностическое логирование поверх `tracing` и `tracing_subscriber`:
- `LogSettings::resolve`: вычисляет уровень, приёмник (`LogTarget`) и пресет формата (`LogFormat`) из `--verbose`, `SYNCUP_LOG` (`trace`/`debug`/`info`/`warn`/`error`/`off`, по умолчанию `info`), `SYNCUP_LOG_FILE` и `SYNCUP_LOG_FORMAT` (`jsonl`/`compact`).
- Перенаправляет вывод через `SYNCUP_LOG_FILE` во внешний файл хоста (`LogTarget::ExternalFile` дописывает строки в существующий лог без создания `.syncup/logs/`, правки `.git/info/exclude` и ротации чужих файлов) или в `stderr`/`-` (`LogTarget::Stderr`). Автономный запуск пишет с ротацией в `.syncup/logs/syncup-YYYYMMDD-HHMMSS-mmm.jsonl` (`MAX_RETAINED_LOGS = 20`) и добавляет каталог в `<git_dir>/info/exclude`.
- Расширяемое форматирование через трейт `LogFormatter`: по умолчанию используется совместимый с DotsKit `JsonLinesFormatter` (`timestamp`, `level`, `category`, `message`, `properties`, `spans`, `exception`), доступны `CompactTextFormatter` и `FnLogFormatter`, а точки входа `install_scoped_with_formatter` / `init_global_with_formatter` позволяют потребителю подменить формат.
- Глобальный перехват сбоев: `init_global` (и `init_global_with_formatter`) автоматически ставит `install_panic_hook` с записью payload, `file:line:column` и backtrace, а `log_core_error` даёт единое верхнеуровневое логирование `CoreError`.
- Модули ядра (`planner`, `snapshot`, `tx`, `strategy`, `journal`, `saga`, `git`, `executor`) и будущий код вызывают стандартные макросы `tracing::{info, debug, trace, warn, error}` и `*_span!` без привязки к приёмнику и форматированию; `install_scoped` изолирует параллельные тесты.

## Изолированные тесты и покрытие по веткам (`crates/syncup-core/tests/` и CI)

- [`common/mod.rs`](../../crates/syncup-core/tests/common/mod.rs): общая фикстура `TempGitRepo`, поднимающая отдельный `tempfile::TempDir` на каждый кейс с локальной неподписываемой конфигурацией Git и `GIT_CONFIG_NOSYSTEM=1` без изменения рабочего каталога процесса или общих переменных среды — тесты безопасно идут параллельно.
- Параметрические наборы тестов на `rstest` без дублей (203 кейса в 8 файлах), разнесённые по компонентам (`path_safety.rs`, `policy.rs`, `planner.rs`, `tx.rs`, `strategy.rs`, `journal_and_saga.rs`, `git_executor.rs`, `diagnostics.rs`).
- Покрытие веток локально и в CI: `cargo +nightly llvm-cov --no-report --workspace --all-targets --branch` выгружает `target/llvm-cov/summary.json`, а `scripts/check-coverage.py` формирует таблицу по файлам и крейтам и проверяет порог `COVERAGE_MIN_BRANCH` (базовый порог в CI — `70%`).

# Архитектура

## Что делает сервер

KorSynk хранит **одну позицию чтения на книгу для пользователя** и отдаёт её в двух протоколах:

| Клиент | Протокол | Точка входа |
| --- | --- | --- |
| CrossPoint (Xteink X3/X4) | KOReader Progress Sync | `/users/*`, `/syncs/*` |
| Moon+ Reader Pro | WebDAV | `/webdav/*` (и путь с `/.Moon+/`) |
| CrossPoint | OPDS 1.2 | `/opds/*` |
| любой | управление сессией Яндекса | `/yandex/session` |

Книги читаются из `BOOKS_DIR` (по умолчанию `books/`), состояние лежит в одном JSON-файле
(`SYNC_STATE`). Внешних СУБД, Redis, очередей и фоновых воркеров нет.

## Рантайм

- Rust 2024, MSRV 1.99; crate `korsynk`, библиотека называется `app` (тесты используют `app::*`).
- Веб-фреймворк — `laravel-rust`; async-рантайм — tokio (multi-thread).
- HTTP-клиент для Яндекса — `reqwest` с rustls, таймаут 30 с.
- Глобальный аллокатор — mimalloc (`src/main.rs`).
- Логи — `tracing` через каналы фреймворка (`LOG_CHANNEL`, `LOG_LEVEL`).
- Сервер слушает `SERVER_HOST`:`SERVER_PORT` (по умолчанию `127.0.0.1:8000`), TLS не терминирует.

## Старт приложения

```text
src/main.rs
  └─ app::configure()            src/app.rs
       ├─ with_services
       │    ├─ Library      : BOOKS_DIR + SYNC_STATE, индекс при INDEX_ON_BOOT
       │    ├─ Yandex       : сессии, кэш каталога, HTTP-клиент
       │    └─ Optimizer    : параметры сжатия картинок
       ├─ with_routing     : routes::sync, routes::opds, routes::yandex
       └─ with_middleware  : webdav_bridge (prepend)
```

Сервисы — ленивые singleton'ы: фабрика выполняется при первом обращении (`Inject<T>` в
handler/middleware/команде). Ошибка в фабрике `Library` (например, битый state-файл) валит первый
запрос, а не старт процесса.

`Library::index()` при старте проходит по `*.epub` верхнего уровня `BOOKS_DIR`, обновляет индекс и
усыновляет записи. Ошибки отдельных книг собираются в отчёт и логируются количеством.

## Слои

| Слой | Где | Правило |
| --- | --- | --- |
| Маршруты | `src/routes/` | только объявление путей и привязка handler'ов |
| Handlers | `src/http/handlers/` | HTTP-разбор, аутентификация, коды ответов, вызов сервисов |
| Middleware | `src/http/middleware/` | `webdav_bridge` — единственное исключение из роутинга |
| Сервисы | `src/services/` | доменная логика, состояние, EPUB, OPDS, Яндекс |
| Поддержка | `src/support/` | хеши документов |
| Конфигурация | `src/config/` | типизированные секции из env |
| Консоль | `src/console/` | `library:index`, `library:inspect` |

Handlers не пишут на диск и не знают формата состояния: всё идёт через `Library`/`Store`.

## Потоки запросов

### KOReader: загрузка позиции

```text
PUT /syncs/progress
  → authenticate: x-auth-user + x-auth-key (MD5) или Basic
  → Library::record_upload
      → book_key(document): book:<id> | doc:<hash>
      → text::parse_xpath → (spine, char_offset)
      → процент: из запроса, иначе из (spine, offset) по индексу
      → Store::save_progress: дальше/новее — сохранить, иначе отказ
  → 200 {"document","timestamp"}
```

### KOReader: выдача позиции

```text
GET /syncs/progress/{document}
  → authenticate
  → Yandex::sync_positions_forced (если у пользователя есть сессия; троттлинг 5 с)
  → book_key(document)
  → progress(username, key)
      есть: XPath из записи, либо построенный из процента
      нет : 404 {}   (не 200 с 0% — см. protocols.md)
```

### Moon+: чтение и запись `.po`

```text
GET  .../.Moon+/Cache/<книга>.epub.po
  → webdav_bridge: is_webdav + Basic
  → book_for_po → Library::po_line
      → координаты Moon+ из samples под текущий процент
  → 200 "timestamp*spine@0#offset:percent%"

PUT  тот же путь
  → parse_po_line
  → book_for_po
      найдена : Library::record_position (+ сэмпл)
      не найдена: Library::record_orphan_position (ключ po:<имя>)
  → 201 (даже если строка не разобралась — клиент не должен зацикливаться)
```

### OPDS: скачивание

```text
GET /opds/download/{document}
  → аутентификация
  → Yandex::find_by_document (книга или глава сериала)
  → уже сохранена? отдать файл (при необходимости починив на месте)
  → иначе Yandex::content → optimizer::prepare → books/<имя>.epub
      (результат prepare применяется, если файл изменился или требует починки)
      → Library::index_with_origin(path, document_uuid, book_uuid)
      → Yandex::sync_positions → позиция усыновляется под book:<id>
  → 200 application/epub+zip
```

## Состояние в памяти

| Что | Защита | Замечание |
| --- | --- | --- |
| `Store.state` | `std::sync::RwLock` | мутация + запись файла под write-lock |
| `Library.chapters` | `Mutex<HashMap<(book_id, spine), Arc<Chapter>>>` | кэш разобранных глав |
| `Yandex.caches` | `Mutex<HashMap<user, Cache>>` | каталог на пользователя |
| `Yandex.episodes` | `Mutex<...>` | главы сериалов по требованию |
| `Yandex.last_forced` | `Mutex<HashMap<user, Instant>>` | не чаще одного pull в 5 с |
| `SessionStore.state` | `RwLock` | `storage/yandex_sessions.json` |

Файловые операции синхронные и выполняются прямо в async-handler'ах: сервер рассчитан на
несколько клиентов и маленький state-файл. Если нагрузка вырастет, первым кандидатом на вынос
будет `Store::persist`, а не логика конвертации.

## Ошибки и логирование

- `laravel::Result` из handler'а превращается фреймворком в `500`.
- Handlers сами возвращают протокольные статусы: `401`, `402`, `404`, `422`, `503`.
- Внутренние ошибки логируются `tracing::error!`, отказы по бизнес-правилам — `info!`.
- Полезные события: `Reader uploaded a position`, `Moon+ position parsed`,
  `Moved earlier progress onto the indexed book`, `Yandex position stored`.

## Границы, о которых легко забыть

- `routes/webdav.rs` пуст: WebDAV обрабатывается до роутера.
- `Library` знает про протоколы больше, чем остальные сервисы: `record_upload`, `po_line`,
  `record_orphan_position`, `apply_yandex_position`. Новый клиент начинается здесь.
- `Store` не удаляет книги, которых больше нет в `BOOKS_DIR`: `remove_missing_books` есть, но
  индекс её не вызывает. Запись остаётся, пока её не уберут из state-файла.
- Индексация не рекурсивная: EPUB во вложенных папках `books/` не найдутся.

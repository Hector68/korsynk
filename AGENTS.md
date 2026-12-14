# AGENTS.md

KorSynk — один HTTP-сервер, который хранит **одну позицию чтения на книгу** и отдаёт её двум
клиентам: CrossPoint (KOReader Progress Sync API) и Moon+ Reader Pro (виртуальный WebDAV).
Внешних СУБД, Redis и `.po`-файлов на диске нет: состояние — JSON в `storage/`.

- Пользовательская установка и настройка клиентов: [README.md](README.md)
- Документация для разработчика: [docs/README.md](docs/README.md)

## Стек и запуск

Rust 2024 (MSRV 1.99), `laravel-rust`, tokio, reqwest (rustls), mimalloc. Бинарник — `korsynk`,
библиотека — `app` (тесты импортируют `app::*`).

```sh
cargo run -- key:generate   # один раз: APP_KEY в .env
cargo run                   # http://127.0.0.1:8000
cargo test                  # 31 unit-тест
cargo clippy --all-targets  # должен быть чистым
cargo run -- library:index
cargo run -- library:inspect "прагматик" --spine 4 --limit 6
cargo run -- library:moon "прагматик" --chapter 15   # таблица оглавления + перевод в spine/offset
```

`cargo fmt` по всему репозиторию не прогонять: он переформатирует файлы, которые уже
отформатированы вручную. Держите стиль соседнего кода.

## Карта кода

| Путь | Ответственность |
| --- | --- |
| `src/main.rs` | allocator + `app::configure().run()` |
| `src/app.rs` | сборка приложения: сервисы, маршруты, глобальный `webdav_bridge` |
| `src/config/mod.rs` | секции `Sync`, `Yandex`, `Optimize` (`#[env(...)]`) |
| `src/routes/` | объявление HTTP-маршрутов |
| `src/http/handlers/` | handlers: HTTP ↔ `services` |
| `src/http/middleware/webdav_bridge.rs` | WebDAV до роутера |
| `src/services/library.rs` | identity книги, конвертация координат, `.po`-строки |
| `src/services/moon.rs` | координаты Moon+ ↔ `(spine, char_offset)` через оглавление |
| `src/services/store.rs` | единственное хранилище состояния (JSON, атомарная запись) |
| `src/services/text.rs` | текстовая модель главы + KOReader XPath |
| `src/services/epub.rs` | container → OPF → spine, размеры |
| `src/services/opds.rs` | генерация OPDS 1.2 |
| `src/services/yandex*.rs` | каталог и сессии Яндекс.Книг |
| `src/services/xhtml.rs`, `optimizer.rs` | починка и оптимизация EPUB |
| `src/support/document_id.rs` | KOReader `partialMD5` и MD5 имени |
| `src/console/mod.rs` | команды `library:*` |

Подробности: [архитектура](docs/architecture.md).

## Инварианты

1. **Состояние только через `Store`.** Никаких прямых записей в `sync_state.json`: каждая
   мутация — temp-файл + `rename`. В памяти — `RwLock<State>`, файловые операции синхронные.
2. **Ключи книги.** `book:<id>` — проиндексированная книга; `doc:<hash>` — неизвестный документ
   читалки; `po:<имя>.po` — неизвестный файл Moon+; `ya:<document_uuid>` — позиция Яндекса до
   скачивания. При индексации/скачивании записи **усыновляются** (`doc:`/`po:`/`ya:` → `book:`),
   побеждает более дальняя позиция.
3. **Прогресс монотонный.** Побеждает более дальний процент; при равенстве — более новая метка.
   Клиент с неверными часами (Moon+ присылает метку на год назад) всё равно двигает книгу вперёд.
   Назад — только через `POST /syncs/progress/reset`. Не «чините» это сравнением timestamp.
4. **Координаты Moon+ — это оглавление, а не spine.** В `.po` `chapter` — 1-based номер записи
   TOC (NCX или `nav.xhtml`, вложенные уровни развёрнуты), `offset` — символы от её анкора;
   процент Moon+ считается по его пагинации и для расстановки не используется. Обе стороны
   переводятся через `moon::Index` (`Library::moon_index`), поэтому XPath в читалку уходит точный.
   Книга без оглавления: координату не выдумываем — отдаём последнюю настоящую строку Moon+.
   Проверено на живом Moon+ на трёх книгах, см. [docs/progress.md](docs/progress.md).
5. **WebDAV не идёт через роутер.** `PROPFIND`/`MKCOL` не маршрутизируются `MethodFilter`; весь
   `/webdav` (и путь с `/.Moon+/`) забирает `webdav_bridge` до сопоставления маршрута.
6. **Контракт протокола.** `402` на занятый логин, `404` на неизвестный документ, `401` +
   `WWW-Authenticate: Basic` — это то, что ждёт прошивка. Меняя статус или форму ответа, обновите
   README и тесты.
7. **Секреты не наружу.** Хранится `md5(password)`, не пароль; cookie Яндекса не возвращается в
   ответах и пишется в файл с правами `0600`. `books/`, `storage/`, `.env` не коммитятся.
8. **Файл для читалки должен быть валидным XML** с `mimetype` первым. Скачанный EPUB проходит
   `optimizer::prepare`; старый чинится при первой выдаче. PNG не перекодируются.
9. **Яндекс — только чтение.** Запись требует CSRF-токен веб-сессии, которого у сервера нет.

## Куда добавлять код

- **Endpoint:** маршрут в `src/routes/*.rs`, handler в `src/http/handlers/`, бизнес-логика в
  `src/services/` (протокольные преобразования живут в `Library`). Ответы — `Response`, ошибки —
  `500` + `tracing::error!`.
- **Настройка:** поле в `Section` в `src/config/mod.rs` + `#[env("NAME", default = "…")]`,
  затем строка в [docs/configuration.md](docs/configuration.md).
- **Команда:** `#[command("name")]` в `src/console/mod.rs`; функции находятся автоматически.
- **WebDAV-метод:** ветка в `webdav::dispatch`; в `routes/webdav.rs` маршруты не добавляются.
- **Новый клиент или схема позиции:** сначала [docs/progress.md](docs/progress.md).

## Проверка перед коммитом

```sh
cargo test && cargo clippy --all-targets
```

Тесты лежат рядом с кодом (`#[cfg(test)]`), внешних фикстур нет: EPUB-архивы собираются прямо
в тесте. Для ручной проверки — `library:inspect`, `curl` из README и эмулятор CrossPoint.

## Документация

| Документ | О чём |
| --- | --- |
| [docs/architecture.md](docs/architecture.md) | сборка, слои, потоки запросов, блокировки |
| [docs/protocols.md](docs/protocols.md) | HTTP API: KOReader, WebDAV, OPDS, сессии |
| [docs/progress.md](docs/progress.md) | три системы координат, XPath, слияние, сброс |
| [docs/state.md](docs/state.md) | `sync_state.json`, сессии, атомарность |
| [docs/library.md](docs/library.md) | индексация, EPUB, XHTML-починка, оптимизация |
| [docs/yandex.md](docs/yandex.md) | каталог, сессии, позиции, ограничения |
| [docs/configuration.md](docs/configuration.md) | все переменные окружения |
| [docs/development.md](docs/development.md) | сборка, тесты, отладка, обновление фреймворка |
| [docs/deployment.md](docs/deployment.md) | musl, compose, reverse-proxy, безопасность |

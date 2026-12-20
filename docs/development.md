# Разработка

## Что нужно

- Rust 1.99+ (edition 2024). Проверка: `rustc --version`.
- Для сборки под Linux — Docker (см. [deployment.md](deployment.md)).
- Больше ничего: БД, Redis и миграции не используются.

## Первый запуск

```sh
cp .env.example .env        # если файла ещё нет
cargo run -- key:generate   # один раз
cargo run                   # http://127.0.0.1:8000
```

`key:generate` создаёт `.env` из `.env.example`, если файла нет, и записывает `APP_KEY`. Повторный
вызов без `--force` не перезаписывает существующий ключ.

## Команды

| Команда | Что делает |
| --- | --- |
| `cargo run` | HTTP-сервер |
| `cargo run -- library:index` | переиндексировать `BOOKS_DIR` |
| `cargo run -- library:inspect "<часть имени>" --spine N --limit M` | показать XPath/offset главы |
| `cargo test` | 31 unit-тест |
| `cargo clippy --all-targets` | статический анализ; должен быть чистым |
| `cargo build --release` | релизный бинарник |

`library:inspect` печатает главу, процент до неё и первые непустые текстовые run'ы с обратным
переводом XPath → offset. Это основной способ проверить, что маппинг книги корректен.

## Тесты

- Все тесты — unit, лежат рядом с кодом в `#[cfg(test)] mod tests`.
- Внешних фикстур нет: EPUB-архивы собираются в памяти (`zip::ZipWriter`), состояние и сессии —
  во временных файлах.
- Покрыты: разбор `.po`, маппинг XPath/координат, слияние и сэмплы, OPDS-экранирование,
  XHTML-починка, оптимизация картинок, хеши, WebDAV-пути и HTTP-даты.

Перед коммитом:

```sh
cargo test && cargo clippy --all-targets
```

`cargo fmt` по всему репозиторию не прогоняйте: часть файлов отформатирована вручную, и глобальный
fmt создаст шум. Форматируйте только новый код или держите стиль соседнего.

## Ручная проверка

### KOReader API

```sh
KEY=$(printf 'secret' | md5)
BASE=http://127.0.0.1:8000

curl -s -X POST "$BASE/users/create" \
  -H 'Content-Type: application/json' \
  -d "{\"username\":\"reader\",\"password\":\"$KEY\"}"

curl -s -H "x-auth-user: reader" -H "x-auth-key: $KEY" "$BASE/users/auth"

curl -s -X PUT "$BASE/syncs/progress" \
  -H "x-auth-user: reader" -H "x-auth-key: $KEY" \
  -H 'Content-Type: application/json' \
  -d '{"document":"<hash>","progress":"/body/DocFragment[2]/body/p[1]/text()[1].0","percentage":10,"device":"curl"}'

curl -s -H "x-auth-user: reader" -H "x-auth-key: $KEY" \
  "$BASE/syncs/progress/<hash>?position_kinds=locator,percentage"

curl -s -X POST "$BASE/syncs/progress/reset" \
  -H "x-auth-user: reader" -H "x-auth-key: $KEY" \
  -H 'Content-Type: application/json' -d '{"document":"<hash>"}'
```

### Moon+ / WebDAV

```sh
curl -s -u reader:secret -X PROPFIND -H 'Depth: 1' "$BASE/webdav"
curl -s -u reader:secret "$BASE/webdav/Apps/Books/.Moon+/Cache/Книга.epub.po"

curl -s -u reader:secret -X PUT \
  --data '1700000000000*4@0#1200:12.5%' \
  "$BASE/webdav/Apps/Books/.Moon+/Cache/Книга.epub.po"
```

### OPDS

```sh
curl -s -u reader:secret "$BASE/opds"
curl -s -u reader:secret "$BASE/opds/books"
```

OPDS требует ту же аутентификацию, что и `/syncs/*`; Basic с открытым паролем подходит.

## Отладка

- Логи: `LOG_LEVEL=debug cargo run` (или `RUST_LOG=korsynk=debug`).
- Состояние: `storage/sync_state.json` — читать глазами, но не редактировать при работающем
  процессе. После остановки сервера файл можно править вручную.
- Индекс и XPath: `library:inspect`.
- Битые книги: `library:index` печатает `skipped <путь>: <ошибка>`.
- HTTP-обмен: `curl -v`; для Moon+ полезно смотреть `PROPFIND`-ответ и путь, который реально
  прислал клиент.

### Частые проблемы

| Симптом | Вероятная причина |
| --- | --- |
| `401` на всех запросах | не совпадает `md5(пароль)`; для Basic проверьте, что клиент шлёт открытый пароль или сохранённый ключ |
| `404` на `GET /syncs/progress/…` | документ не сопоставился с книгой: файла нет в `books/`, другое имя/байты |
| Позиция «не двигается» | сохранённая позиция дальше; сервер отвечает `200`, но запись не меняет. Проверьте state, при необходимости `reset` |
| Moon+ показывает старое место | мало сэмплов: прочитайте книгу в Moon+ один раз, чтобы появились его координаты |
| `403`/`404` при скачивании OPDS | книга недоступна по подписке или удалена |
| `503` в OPDS | сессия Яндекса истекла или сервис недоступен |
| Книга не появилась в OPDS | она не скачана и не проиндексирована; OPDS строится из каталога Яндекса |
| EPUB не индексируется | битый XML/нет `container.xml`; сервер не чинит книги при обычной индексации |
| EPUB не находится | он лежит во вложенной папке: индексация не рекурсивная |

## Соглашения кода

- Модуль начинается с `//!`: зачем он существует и какое поведение неочевидно.
- Комментарии объясняют **почему**, а не пересказывают код. Примеры в `store.rs` и `text.rs`
  показывают ожидаемый уровень.
- Handler разбирает HTTP и вызывает сервис; доменная логика и преобразования — в `services`.
- Ошибки сервисов — `services::store::Error(String)` или `laravel::Error`; handler сам выбирает
  протокольный статус.
- Логирование — только через `tracing`; в сообщениях есть контекст (`document`, `book_key`,
  `percentage`), но никогда нет паролей и cookie.
- Внешние эффекты (запись файла, сеть) не добавляются в `Store` без необходимости: `Store` — про
  состояние, `Library` — про книги и координаты.

## Как расширять

### Новый HTTP-эндпоинт

1. `src/routes/<домен>.rs`: `route.get("/path/{param}", handler);`
2. `src/http/handlers/<домен>.rs`: сигнатура с `Inject<T>`, `Params<T>`, `Request`.
3. Бизнес-логика — в `src/services/`; если это про позиции, начните с `Library`.
4. Тест на чистую функцию (разбор/построение), а не на весь HTTP-стек.

### Новый WebDAV-метод

Ветка в `webdav::dispatch` (`src/http/handlers/webdav.rs`). В `src/routes/webdav.rs` ничего не
добавляется: маршрутизатор не умеет `PROPFIND`/`MKCOL`.

### Новая настройка

См. [configuration.md](configuration.md#как-добавить-настройку).

### Новая команда

`#[command("name")] pub async fn …` в `src/console/mod.rs`; функции находятся автоматически, если
модуль объявлен. Параметры — clap-аргументы, внедряемые (`Inject<T>`, `&mut Console`) исключаются
из CLI.

## Обновление laravel-rust

Фреймворк до 1.0 меняет публичный API в минорных версиях. Порядок:

1. Поднимите версию в `Cargo.toml` (сейчас `laravel-rust = { version = "0.4", default-features = false }`)
   и выполните `cargo update -p laravel-rust`.
2. Прочитайте встроенный гайд установленного крейта — он содержит миграции для каждой версии:

   ```sh
   find "$HOME/.cargo/registry/src" -path '*/laravel-rust-*/docs/upgrade.md' | sort -V | tail -1
   ```

3. Примените изменения, которые касаются кода, и проверьте `cargo test`, `cargo clippy
   --all-targets` и smoke-тесты из этого документа (сервер, `/health`, KOReader и WebDAV).

Что изменилось в 0.3 и важно здесь: сервер закрывает idle-соединения через 75 с
(`SERVER_IDLE_TIMEOUT`); CSRF-ошибки теперь `403` вместо `419`; API БД унифицирован (этот проект
БД не использует).

## Полезные ссылки

- Фреймворк: <https://laravel.com/rust/docs> (routing, container, console, configuration, logging).
- Поведение прошивки, которое мы повторяем: `ChapterXPathResolver.cpp`, `Epub::calculateProgress`,
  `epub-optimizer.js` (описаны в комментариях `text.rs`, `epub.rs`, `optimizer.rs`).
- Внутренние детали: [architecture.md](architecture.md), [progress.md](progress.md).

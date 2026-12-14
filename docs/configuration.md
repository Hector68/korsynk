# Конфигурация

Настройки читаются из окружения (переменные процесса имеют приоритет над `.env`). Секции описаны
типизированно в `src/config/mod.rs`; значение по умолчанию — часть объявления `#[env]`.

## Приложение (фреймворк)

| Переменная | По умолчанию | Смысл |
| --- | --- | --- |
| `APP_NAME` | `Laravel` (в `.env.example` — `KorSynk`) | имя приложения |
| `APP_ENV` | `production` | `local` включает менее строгий режим |
| `APP_KEY` | — | ключ шифрования; создаётся `cargo run -- key:generate` |
| `APP_DEBUG` | `false` | подробные страницы ошибок; в продакшене только `false` |
| `APP_URL` | `http://localhost` | публичный адрес; хост-проверка и абсолютные ссылки OPDS |
| `LOG_CHANNEL` | `stderr` | `stderr`, `daily` или список через запятую |
| `LOG_LEVEL` | `info` | уровень логов; `RUST_LOG` имеет приоритет |
| `SERVER_HOST` | `127.0.0.1` | адрес прослушивания; в контейнере — `0.0.0.0` |
| `SERVER_PORT` | `8000` | порт |
| `SERVER_SHUTDOWN_TIMEOUT` | `20` | секунды на завершение запросов по сигналу |
| `SERVER_IDLE_TIMEOUT` | `75` | секунды простоя соединения (включая ожидание заголовков), `0` — не закрывать |
| `SERVER_MAX_CONNECTIONS` | `8192` | одновременные соединения, `0` — без лимита |
| `SERVER_MAX_FILE_UPLOADS` | `20` | файлов в одном запросе |
| `SERVER_MAX_INPUT_VARS` | `1000` | полей формы в одном запросе |

В `production` фреймворк отвечает только на host из `APP_URL` и его поддомены. Если приложение
живёт под путём за reverse-proxy, `APP_URL` должен совпадать с публичным адресом целиком
(`https://example.com/korsynk`), хотя прокси срезает префикс.

## Синхронизация (`Sync`)

| Переменная | По умолчанию | Смысл |
| --- | --- | --- |
| `BOOKS_DIR` | `books` | каталог EPUB; сканируется только верхний уровень |
| `SYNC_STATE` | `storage/sync_state.json` | единственный файл состояния |
| `WEBDAV_USER` | пусто | необязательный статический логин WebDAV |
| `WEBDAV_PASSWORD` | пусто | пароль к нему (открытый текст, сравнивается как есть) |
| `INDEX_ON_BOOT` | `true` | переиндексировать `BOOKS_DIR` при старте |

`WEBDAV_USER`/`WEBDAV_PASSWORD` действуют только в WebDAV-мосте, не в KOReader-эндпоинтах. Если
`WEBDAV_USER` пуст, Moon+ аутентифицируется как обычный зарегистрированный пользователь
(`md5(пароль)`).

Логические значения в секциях приложения: `false`, `0`, `no` — выключено; всё остальное —
включено. Регистр учитывается.

## Яндекс.Книги (`Yandex`)

| Переменная | По умолчанию | Смысл |
| --- | --- | --- |
| `YANDEX_COOKIE` | пусто | cookie залогиненного `books.yandex.ru` (fallback) |
| `YANDEX_USER` | пусто | публичный id библиотеки |
| `YANDEX_BASE` | `https://books.yandex.ru/p/api/v5` | базовый адрес API |
| `YANDEX_OWNER` | `korsynk` | чья запись получает позиции из fallback-сессии |
| `YANDEX_SESSIONS` | `storage/yandex_sessions.json` | файл сессий (права `0600`) |
| `YANDEX_SYNC_INTERVAL` | `60` | секунды между обновлениями каталога |
| `YANDEX_SYNC` | `true` | `false` отключает только fallback из окружения |

Fallback включается, когда `YANDEX_SYNC` не выключен **и** заданы и `YANDEX_COOKIE`, и
`YANDEX_USER`. Сохранённые через `POST /yandex/session` сессии работают независимо от
`YANDEX_SYNC`.

## Оптимизация EPUB (`Optimize`)

| Переменная | По умолчанию | Смысл |
| --- | --- | --- |
| `OPTIMIZE_IMAGES` | `true` | перекодировать JPEG-картинки |
| `OPTIMIZE_MAX_WIDTH` | `480` | максимальная ширина (не растягивает) |
| `OPTIMIZE_MAX_HEIGHT` | `800` | максимальная высота |
| `OPTIMIZE_JPEG_QUALITY` | `85` | quality JPEG, clamp `1..100` |
| `OPTIMIZE_GRAYSCALE` | `true` | переводить в оттенки серого |

Даже при `OPTIMIZE_IMAGES=false` `mimetype` и починка XHTML выполняются: без них прошивка не
проиндексирует книгу.

## Минимальный `.env`

```ini
APP_NAME=KorSynk
APP_ENV=local
APP_KEY=
APP_DEBUG=true
APP_URL=http://localhost:8000

LOG_CHANNEL=stderr
LOG_LEVEL=info

SERVER_HOST=127.0.0.1
SERVER_PORT=8000
```

`cargo run -- key:generate` заполнит `APP_KEY` (и создаст `.env` из `.env.example`, если файла не
было). Остальные переменные необязательны.

## Как добавить настройку

1. Добавьте поле в подходящую `Section` в `src/config/mod.rs`:

   ```rust
   #[env("MY_SETTING", default = "10")]
   pub my_setting: String,
   ```

2. Приведите тип в методе-аксессоре (`parse`, `clamp`, `matches!`), как это сделано в
   `Optimize::options`.
3. Прочитайте значение через `app.config().section::<MySection>()` в фабрике сервиса или
   `Section<MySection>` в handler'е.
4. Добавьте строку в таблицу этого документа и, если нужно, в `.env.example`.

Секции доступны только после старта конфигурации; в service provider'ах используйте `app.config()`.

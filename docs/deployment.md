# Выкатка

Сервер — один статический бинарник. Рядом нужны только `books/`, `storage/` и `.env`; базы данных
и фоновых сервисов нет.

## Сборка под Linux

Проще всего собрать в контейнере (glibc на хосте не нужна, бинарник получается musl-статическим):

```sh
docker run --rm --platform linux/amd64 -v "$PWD":/app -w /app \
  -v korsynk-cargo:/usr/local/cargo/registry \
  rust:alpine cargo build --release
```

Готовый файл — `target/release/korsynk`. Для другой архитектуры поменяйте `--platform`
(`linux/arm64` для Raspberry Pi и подобных).

## Раскладка на сервере

```text
/srv/korsynk/
├── korsynk                  # бинарник
├── .env                     # APP_KEY, SERVER_*, YANDEX_*
├── books/                   # EPUB, принадлежат пользователю
└── storage/
    ├── sync_state.json      # состояние
    └── yandex_sessions.json # сессии Яндекса (0600)
```

Права: процесс должен читать и писать `books/` и `storage/`. `storage/` содержит MD5-ключи,
историю чтения и cookie — не давайте доступ посторонним (например, `chmod 700 storage`).

## docker-compose

```yaml
services:
  korsynk:
    image: alpine:3.20
    command: ["/app/korsynk"]
    volumes: ["/srv/korsynk:/app"]
    working_dir: /app
    env_file: ["/srv/korsynk/.env"]
    restart: unless-stopped
```

`SERVER_HOST` в `.env` должен быть `0.0.0.0`, иначе порт будет слушаться только внутри контейнера.
TLS терминирует reverse-proxy.

## systemd

```ini
[Unit]
Description=KorSynk reading sync
After=network-online.target

[Service]
WorkingDirectory=/srv/korsynk
ExecStart=/srv/korsynk/korsynk
EnvironmentFile=/srv/korsynk/.env
Restart=on-failure
User=korsynk

[Install]
WantedBy=multi-user.target
```

## Reverse-proxy

Сервер говорит по HTTP. Наружу — HTTPS на прокси. Префикс пути допустим, но `APP_URL` должен
совпадать с публичным адресом целиком.

### Caddy

```caddyfile
example.com {
    handle_path /korsynk/* {
        reverse_proxy 127.0.0.1:8000
    }
}
```

`APP_URL=https://example.com/korsynk`.

### nginx

```nginx
location /korsynk/ {
    proxy_pass http://127.0.0.1:8000/;   # слэш в конце срезает префикс
    proxy_set_header Host $host;
    proxy_set_header X-Forwarded-Proto $scheme;
    proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
}
```

WebDAV проходит через тот же location: `PROPFIND` — обычный HTTP-метод, а мост дополнительно
узнаёт трафик Moon+ по `/.Moon+/` и методам `PROPFIND`/`MKCOL`. Отдельный `location` для WebDAV не
нужен.

Сервер закрывает простаивающее соединение через 75 секунд (`SERVER_IDLE_TIMEOUT`). Если прокси
держит upstream-соединения дольше, поднимите этот таймаут или выставьте `SERVER_IDLE_TIMEOUT=0`.

## Обновление

1. Соберите новый бинарник.
2. Остановите сервис.
3. Замените `korsynk` (старый сохраните для отката).
4. Запустите сервис.

`sync_state.json` и `yandex_sessions.json` переживают замену. При откате на старую версию
убедитесь, что она понимает текущий формат состояния (поля добавляются с `#[serde(default)]`, но
новые данные старыми версиями игнорируются).

Не запускайте два процесса на одном `storage/sync_state.json`: каждый держит состояние в памяти, и
записи затирают друг друга.

## Проверка после выкатки

```sh
curl -fsS https://example.com/korsynk/health        # "korsynk"
curl -fsS -u reader:secret https://example.com/korsynk/opds >/dev/null
```

`/` и `/health` не требуют аутентификации, поэтому годятся для внешнего healthcheck.

## Безопасность

- `APP_DEBUG=false` в продакшене: иначе внутренние ошибки отдают подробности.
- `APP_KEY` — уникальный для стенда; не коммитить `.env`.
- Пароли пользователей хранятся только как MD5 (это требование протокола, не выбор сервера).
  Открытый пароль Moon+ по сети виден прокси, поэтому снаружи обязателен HTTPS.
- Cookie Яндекса — bearer-credential: файл `0600`, не попадает в логи и ответы.
- `GET /users/key` — диагностический и не секретный.
- Ограничьте доступ к `/srv/korsynk/storage` на уровне пользователя ОС.
- Regular backup: `sync_state.json`, `yandex_sessions.json`, `books/`.

## Ограничения эксплуатации

- TLS не терминируется самим сервером.
- Один экземпляр на state-файл; горизонтальное масштабирование не поддержано.
- Каталог `books/` сканируется нерекурсивно; EPUB складывайте в корень.
- Позиции Яндекса — только чтение; запись в Яндекс не выполняется.
- Файлы книг и состояние — не в git; в репозитории только `.gitkeep`.

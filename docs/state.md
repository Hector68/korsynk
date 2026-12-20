# Состояние и файлы

## Где что лежит

| Путь | Переменная | Содержимое |
| --- | --- | --- |
| `books/` | `BOOKS_DIR` | EPUB, которые индексируются |
| `storage/sync_state.json` | `SYNC_STATE` | пользователи, индекс книг, позиции, сэмплы |
| `storage/yandex_sessions.json` | `YANDEX_SESSIONS` | cookie Яндекса на пользователя (права `0600`) |

Каталоги создаются по мере необходимости: `Store::open` создаёт родителя state-файла, а `index()` —
`BOOKS_DIR` (при старте, если включён `INDEX_ON_BOOT`, или по команде `library:index`). В репозитории
`books/` и `storage/` игнорируются, кроме `.gitkeep`.

## Формат `sync_state.json`

Один JSON-объект; всё, что не описано, при чтении получает `Default` благодаря `#[serde(default)]`.

```json
{
  "books": [
    {
      "id": 3,
      "filename": "Программист-прагматик.epub",
      "path": "books/Программист-прагматик.epub",
      "title": "Программист-прагматик",
      "authors": "Эндрю Хант, Дэвид Томас",
      "hash_binary": "<partialMD5>",
      "hash_filename": "<md5 имени>",
      "byte_size": 4932587,
      "mtime_ms": 1733500000000,
      "spine": [
        { "href": "OEBPS/ch01.xhtml", "size": 18234, "cumulative": 18234 }
      ],
      "yandex_document_uuid": null,
      "yandex_book_uuid": null
    }
  ],
  "users": {
    "reader": { "key": "<md5 пароля>", "created_ms": 1733500000000 }
  },
  "progress": {
    "reader": {
      "book:3": {
        "book_key": "book:3",
        "book_id": 3,
        "spine": 9,
        "char_offset": 17775,
        "xpath": "/body/DocFragment[10]/body/h2[12]/text()[1].0",
        "percentage": 0.476323,
        "device": "CrossPoint",
        "device_id": "x3",
        "timestamp_ms": 1733500000000,
        "cfi": null,
        "moon_samples": []
      }
    }
  },
  "samples": {
    "reader": {
      "book:3": [
        { "percentage": 0.038, "spine": 1, "char_offset": 12270 }
      ]
    }
  }
}
```

### `Book`

| Поле | Смысл |
| --- | --- |
| `id` | присваивается `max(id)+1`, стабилен; используется в `book:<id>` |
| `path` | ключ upsert'а: одна и та же книга обновляется, а не дублируется |
| `hash_binary` | KOReader `partialMD5` содержимого |
| `hash_filename` | `md5(filename)` — режим `Filename` |
| `spine[].size` | распакованный размер XHTML-главы |
| `spine[].cumulative` | сумма размеров до конца главы |
| `yandex_document_uuid` | документ, из которого скачан файл; связывает CFI и запись |
| `yandex_book_uuid` | uuid книги в каталоге Яндекса (для сериалов) |

При переиндексации существующей записи `yandex_*` не затираются `None`: связь с каталогом
сохраняется.

### `Progress`

| Поле | Смысл |
| --- | --- |
| `book_key` | `book:<id>`, `doc:<hash>`, `po:<имя>` или `ya:<uuid>` |
| `book_id` | `Some(id)` только для `book:` |
| `spine`, `char_offset` | для `book:` — координаты EPUB; для `po:` — координаты Moon+ |
| `xpath` | присланный читалкой или пустой |
| `percentage` | `0..1` |
| `device`, `device_id` | как прислал клиент, либо `Moon+ Reader`/`yandex` |
| `timestamp_ms` | миллисекунды; для `.po` нормализуются из секунд |
| `cfi` | CFI Яндекса, начало диапазона которого дало позицию; fallback на процент, если путь не совпал |
| `moon_samples` | снимок сэмплов на момент записи; источник истины — `samples`, чтение объединяет оба места |

### `samples`

`username → book_key → [MoonSample]`, до 64 на книгу. Хранится отдельно от `progress`, чтобы
сброс позиции не уничтожил калибровку координат Moon+. `Store::moon_samples` при чтении добавляет
сэмплы из старого `Progress.moon_samples`.

### `users`

Ключ — MD5 пароля в hex. Открытый пароль не хранится и не логируется. `created_ms` — время
создания.

## `yandex_sessions.json`

```json
{
  "sessions": {
    "reader": {
      "login": "reader",
      "public_id": "1234567890",
      "cookie": "Session_id=…; sessionid2=…",
      "saved_at": 1733500000000
    }
  }
}
```

- Файл создаётся с правами `0600` (Unix), запись — temp + `rename`.
- Cookie — bearer-credential: в ответах API не возвращается.
- Если файла нет, используется `YANDEX_COOKIE` для `YANDEX_OWNER` (совместимость со старой
  однопользовательской установкой). После `POST /yandex/session` запись переезжает в файл.

## Атомарность и конкурентность

```text
Store::persist:
  serde_json::to_vec_pretty(state)
  → write("sync_state.json.tmp")
  → rename("sync_state.json.tmp", "sync_state.json")
```

- Читатель никогда не увидит половину файла; при падении остаётся либо старый, либо новый файл.
- `fsync` не вызывается: при потере питания возможна потеря последней записи, но не порча файла.
- Один процесс = один `Store` под `RwLock`. **Два процесса на одном state-файле не поддерживаются**:
  rename атомарен, но обновления из памяти разных процессов затирают друг друга.
- Файловые операции выполняются под write-lock, поэтому запись блокирует другие мутации, но не
  чтения.

## Восстановление и сброс

- Битый JSON → ошибка при первом обращении к `Library`; сервер не стартует «наполовину».
- Пустой файл трактуется как пустое состояние.
- Удаление `sync_state.json` при работающем процессе не сбрасывает позиции: они уже в памяти, и
  следующая запись вернёт файл. Остановите процесс, затем удаляйте.
- Штатный сброс — `POST /syncs/progress/reset` (`document` или `all: true`); он не трогает сэмплы.
- Книги, удалённые из `BOOKS_DIR`, остаются в индексе: `remove_missing_books` существует, но
  автоматически не вызывается.

## Резервные копии

Достаточно двух файлов (`sync_state.json`, `yandex_sessions.json`) и `books/`. State содержит
MD5-ключи пользователей, историю чтения и cookie Яндекса — обращаться как с секретом.

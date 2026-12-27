# Локальная база handy-keys

Источник: https://crates.io/api/v1/crates/handy-keys/0.3.5/download

SHA256 архива (проверен перед распаковкой): `a38835faa2713931599234a357985a051474c556bc19b8ce124ecb00bee89154`.
Исходный commit из `.cargo_vcs_info.json`: `bff289bd47e85f58677b8b6aaa9fdcda9c818d5a`.

Перенесена только существующая дельта форка `egsok/handy-keys-fork@2a1ae0b6d214470f3d95c4e5d71ce38f30e518ec`:

- `src/lib.rs`, `src/platform/windows/mod.rs`: экспорт `modifier_resync_count()`; на остальных ОС возвращает 0.
- `src/platform/windows/listener.rs`: атомарный счётчик фактических коррекций stale/adopt и приоритет потока `THREAD_PRIORITY_TIME_CRITICAL`.
- `Cargo.toml`: Windows feature `Win32_System_Threading`, необходимый существующему приоритету.

Формула upstream 0.3.5 сохранена: `stale_modifiers(ctx.current_modifiers, physical | ctx.swallowed_modifiers)`. Обработка проглоченных press/repeat/release и сброс после смены сессии не заменялись старой реализацией.

Получение и чтение исходников выполнены без запуска кода. Cargo build/test не выполнялись. `Cargo.toml.orig` и `.cargo_vcs_info.json` сохраняют исходное происхождение архива; действующий манифест — `Cargo.toml`.

## Диагностика Windows от 18.12.2026

В диагностической ветке `HookTrace` передаётся вместе с событием от хука до `HotkeyEvent`. У обычной клавиши источник `key`, у модификатора `modifier`, у синтетического отпускания при сверке состояния `reconcile`. У последнего нет исходного времени клавиатуры и флага инъекции. Флаг `injected=false` сам по себе не доказывает физическое отпускание. Для времени добавлен `Win32_System_SystemInformation`.

В хуке нет записи в лог. Handy выводит эти данные для действия `transcribe` на уровне Debug. Содержимое `dwExtraInfo` не сохраняется, только признак ненулевого значения. Поля диагностики исключены из serde. При обновлении форка учесть изменение Rust-структур Windows и тесты происхождения события в `manager.rs` и `listener.rs`.

## Диагностика несработавших нажатий от 22.12.2026

`src/near_miss.rs` и `HotkeyManager::try_recv_near_miss()` (только Windows): попытки Ctrl+Space, которые дошли до хука, но не совпали с горячей клавишей. Сообщается только о Ctrl и Space рядом с Ctrl, другие клавиши лишь завершают попытку. Обработка идёт в потоке менеджера, хук не изменён. Комбинация задана в коде, поэтому приложение пишет эти строки, только если диктовка назначена на Ctrl+Space.

# Локальная база transcribe-cpp-sys

Источник: https://crates.io/api/v1/crates/transcribe-cpp-sys/0.6.0/download

SHA-256 архива (проверен перед распаковкой): `7f20aca77f01e07a7080ee850286b03518e65514b7478348287d2c7a7c69473e`, он же стоял в `Cargo.lock`.
Исходный commit из `.cargo_vcs_info.json`: `fcdf11ce393741db1bf7a84c9d3b6d74c6684866` (handy-computer/transcribe.cpp, MIT; ggml внутри — MIT).

В этом коммите исходники лежат без изменений. Правки форка идут следующими коммитами и описаны ниже.

## Ускорение GigaAM и ggml, 27.12.2026

Дельта к 0.6.0 равна сумме двух патчей, из которых собран испытанный комплект `windows-gigaam-night-qos-20261227`: `gigaam-night-0.6.0.patch` (SHA-256 `ee6bb0c6046c634a67df8c3065b0c2464c59e1346bf0291808dc59bdc4c25a0c`) и `R5-delta-r1b-p2.patch` (`cf7ff553a18ac89786196500c13901d1539ee43b33582a3d9335f9eafdb1e319`).

- `src/arch/gigaam/mel.*`, `encoder.*`: таблицы FFT для n_fft = 320, границы фильтров, подготовка графа энкодера.
- `src/arch/gigaam/decoder.*`, `joint_screen.h`, `joint_kernel.h`, `joint_avx.cpp`: отсев классов joint по доказанной верхней границе, проекции AVX2 с проверкой процессора при запуске, кэш входа LSTM по токену. Ядра AVX2 собираются только MSVC x64 19.50 и новее, иначе работает прежний путь.
- `src/arch/gigaam/caller_qos.h`, `model.cpp`: пока идёт распознавание Zapformer на Vulkan, поток просит Windows не переводить его в экономный режим.
- `ggml/src/ggml-cpu/`: динамическая раздача плиток Q8_0 и срезов F32 вместо равных долей. Ускоряет процессоры, где есть быстрые и медленные ядра. На AVX-512 почти не действует.
- `ggml/src/ggml-vulkan/ggml-vulkan.cpp`: дешёвая проверка зависимостей в `ggml_vk_graph_optimize`, порядок операций прежний.

Правки в `ggml/` общие для всех моделей. Проверка 27.12 на i9-14900K и RTX 5070 Ti: текст GigaAM ML2 и v4 совпал с базой на 41 записи (Vulkan) и 23 (CPU). Turbo, Breeze, Parakeet v3 и Ultra, Canary 1B v2 и Qwen3-ASR совпали везде, где сама база повторяема.

При обновлении движка: сначала заменить исходники целиком, затем переносить дельту и повторить сверку текста.

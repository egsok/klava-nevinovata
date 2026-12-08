## Что изменилось в 0.10.3-2

### Новые модели GigaAM для русского

Появилась **GigaAM v4** — модель для русского и английского. Рекомендую попробовать: откройте **Модели** и скачайте её из общего списка. Пунктуацию и заглавные буквы она расставляет сама. Подсказка **Transcription Prompt** работает только с моделями Whisper, на GigaAM она не влияет. Рекомендацией мастера первого запуска остаётся **Breeze-ASR-25**.

Ещё в каталоге появилась **GigaAM Multilingual v2**: русский, английский и ещё 19 языков. Её можно найти через поиск на странице **Модели**, в разделе **Не проверены**.

### Остальное

- Движок распознавания обновлён до transcribe-cpp 0.6.0. В нашем замере Breeze-ASR-25 распознаёт примерно на 10 % быстрее при том же качестве.
- Обновлено оформление в фирменном стиле: поля, переключатели, рамки и скругления в светлой и тёмной теме. Выпадающие списки в настройках теперь одной ширины.
- **Размер истории** сохраняется по Enter или при выходе из поля, а не на каждое нажатие клавиши. Если новый лимит удалит записи, приложение сначала спросит. Раньше в режиме удаления «по лимиту» записи могли удалиться уже во время ввода числа. Наибольшее значение — 999 999.
- Если значок в трее выключен, крестик теперь закрывает программу. Раньше она продолжала работать без окна и без значка. При включённом значке всё как прежде.
- Если микрофон в Windows не принимает звуковой буфер 500 мс, приложение переключается на стандартный размер буфера.
- Кнопка отмены в окне записи переведена на язык интерфейса.

### Если вы пропустили 0.10.1-3

Для русской диктовки с английскими словами мастер рекомендует **Breeze-ASR-25**. Если вы пользуетесь **Whisper Large v3 Turbo**, выберите русский язык распознавания и пресет **V3 — Ru-En**. [Подробнее о моделях и настройке](https://github.com/egsok/klava-nevinovata/releases/tag/v0.10.1-3).

## Changes in 0.10.3-2

### New GigaAM models for Russian

**GigaAM v4** is here: a model for Russian and English. We recommend trying it: open **Models** and download it from the main list. It adds punctuation and capitals itself. The **Transcription Prompt** only applies to Whisper models, so it has no effect on GigaAM. Setup still recommends **Breeze-ASR-25**.

The catalog also adds **GigaAM Multilingual v2**: Russian, English and 19 more languages. Find it by searching on the **Models** page, in the **Untested** section.

### Also in this release

- The speech engine is updated to transcribe-cpp 0.6.0. In our benchmark Breeze-ASR-25 transcribes about 10% faster with the same quality.
- Refreshed brand styling for fields, toggles, borders and corners in the light and dark themes. Dropdowns in settings now share one width.
- **History Limit** is applied on Enter or when you leave the field, not on every keystroke. If the new limit would delete entries, the app asks first. Previously, with "preserve limit" retention, entries could be deleted while you were still typing. The maximum is 999,999.
- With the tray icon turned off, closing the window now quits the app. Previously it kept running with no window and no icon. Nothing changes when the tray icon is on.
- On Windows, if a microphone rejects the 500 ms audio buffer, the app falls back to the default buffer size.
- The cancel button in the recording overlay now follows the interface language.

### If you missed 0.10.1-3

Setup recommends **Breeze-ASR-25** for Russian dictation mixed with English. If you use **Whisper Large v3 Turbo**, select Russian as the transcription language and choose the **V3 — Ru-En** prompt. [Model recommendations and setup details](https://github.com/egsok/klava-nevinovata/releases/tag/v0.10.1-3).

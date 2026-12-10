## Что изменилось в 0.10.3-3

### Новые модели GigaAM для русского

Появилась **GigaAM v4** — модель для русского и английского. Рекомендую попробовать: откройте **Модели** и скачайте её из общего списка. Пунктуацию и заглавные буквы она расставляет сама. Подсказка **Transcription Prompt** работает только с моделями Whisper, на GigaAM она не влияет. Рекомендацией мастера первого запуска остаётся **Breeze-ASR-25**.

Там же — **GigaAM Multilingual v2 ru+en**: Multilingual v2, в которой русский язык перенастроен на речь с английскими терминами. Русский для неё означает «русский + английский», остальные языки работают как в оригинале. На нашем наборе русских записей она распознаёт на уровне Breeze-ASR-25. Модель опубликована в репозитории форка на Hugging Face, приложение скачивает закреплённую версию и сверяет файл.

Исходная **GigaAM Multilingual v2** (русский, английский и ещё 19 языков) тоже есть в каталоге: её можно найти через поиск на странице **Модели**, в разделе **Не проверены**.

### Тихая речь

Приложение не отдаёт модели почти беззвучные записи: на тишине Whisper выдумывает фразы. Раньше запись отсекалась по средней громкости целиком, поэтому тихая диктовка с длинными паузами могла вернуться пустой. Теперь приложение смотрит и на короткие отрезки внутри записи: если в одном месте звук держится на уровне речи — обычно это от трети секунды подряд, — запись проходит, даже когда вокруг длинные паузы. Очень тихое или совсем короткое слово в тишине может по-прежнему не пройти. На наших записях шума без голоса — фон комнаты, клавиатура, стук, дыхание — модель по-прежнему не вызывается.

### Остальное

- Движок распознавания обновлён до transcribe-cpp 0.6.0. В нашем замере Breeze-ASR-25 распознаёт примерно на 10 % быстрее при том же качестве.
- Обновлено оформление в фирменном стиле: поля, переключатели, рамки и скругления в светлой и тёмной теме. Выпадающие списки в настройках теперь одной ширины. Надпись в окне записи во время расшифровки больше не двоится.
- **Размер истории** сохраняется по Enter или при выходе из поля, а не на каждое нажатие клавиши. Если новый лимит удалит записи, приложение сначала спросит. Раньше в режиме удаления «по лимиту» записи могли удалиться уже во время ввода числа. Наибольшее значение — 999 999.
- Если значок в трее выключен, крестик теперь закрывает программу. Раньше она продолжала работать без окна и без значка. При включённом значке всё как прежде.
- Если микрофон в Windows не принимает звуковой буфер 500 мс, приложение переключается на стандартный размер буфера.
- Кнопка отмены в окне записи переведена на язык интерфейса.

### Если вы пропустили 0.10.1-3

Для русской диктовки с английскими словами мастер рекомендует **Breeze-ASR-25**. Если вы пользуетесь **Whisper Large v3 Turbo**, выберите русский язык распознавания и пресет **V3 — Ru-En**. [Подробнее о моделях и настройке](https://github.com/egsok/klava-nevinovata/releases/tag/v0.10.1-3).

## Changes in 0.10.3-3

### New GigaAM models for Russian

**GigaAM v4** is here: a model for Russian and English. We recommend trying it: open **Models** and download it from the main list. It adds punctuation and capitals itself. The **Transcription Prompt** only applies to Whisper models, so it has no effect on GigaAM. Setup still recommends **Breeze-ASR-25**.

Next to it is **GigaAM Multilingual v2 ru+en**: Multilingual v2 with its Russian setting retuned for speech with English terms. For this model Russian means Russian plus English; other languages work as in the original. On our set of Russian recordings it matches Breeze-ASR-25. The model is published in the fork's Hugging Face repository; the app downloads a pinned revision and verifies the file.

The original **GigaAM Multilingual v2** (Russian, English and 19 more languages) is still in the catalog: find it by searching on the **Models** page, in the **Untested** section.

### Quiet speech

The app doesn't pass near-silent recordings to the model, because Whisper makes up phrases on silence. Previously a recording was judged by its overall loudness, so a quiet dictation with long pauses could come back empty. Now the app also looks at short stretches inside a recording: if sound stays at speech level in one place — usually from about a third of a second in a row — the recording passes even with long pauses around it. A very quiet or very short word in silence may still not pass. On our recordings of noise without a voice — room tone, typing, knocks, breathing — the model is still not called.

### Also in this release

- The speech engine is updated to transcribe-cpp 0.6.0. In our benchmark Breeze-ASR-25 transcribes about 10% faster with the same quality.
- Refreshed brand styling for fields, toggles, borders and corners in the light and dark themes. Dropdowns in settings now share one width. The label in the recording overlay no longer looks doubled while transcribing.
- **History Limit** is applied on Enter or when you leave the field, not on every keystroke. If the new limit would delete entries, the app asks first. Previously, with "preserve limit" retention, entries could be deleted while you were still typing. The maximum is 999,999.
- With the tray icon turned off, closing the window now quits the app. Previously it kept running with no window and no icon. Nothing changes when the tray icon is on.
- On Windows, if a microphone rejects the 500 ms audio buffer, the app falls back to the default buffer size.
- The cancel button in the recording overlay now follows the interface language.

### If you missed 0.10.1-3

Setup recommends **Breeze-ASR-25** for Russian dictation mixed with English. If you use **Whisper Large v3 Turbo**, select Russian as the transcription language and choose the **V3 — Ru-En** prompt. [Model recommendations and setup details](https://github.com/egsok/klava-nevinovata/releases/tag/v0.10.1-3).

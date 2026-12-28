## Что изменилось в 0.10.3-4

### GigaAM стала быстрее на Windows

**GigaAM v4** и **GigaAM Multilingual v2** (обе версии, в том числе ru+en) распознают быстрее, чем в 0.10.3-3. На видеокарте RTX 5070 Ti короткие диктовки до 30 секунд ускорились примерно в 3,5 раза на v4 и в 5,5 раза на Multilingual v2 ru+en, на длинных записях выигрыш ещё больше. На процессоре i9-14900K обе модели быстрее примерно в 1,3 раза, на коротких диктовках прирост может быть меньше. Текст на 41 проверочной записи совпал с прежним. На другом железе выигрыш может отличаться.

Замер сделан только на Windows. На macOS и Linux скорость не мерили.

### Конец последнего слова

После отпускания клавиши запись идёт ещё 0,1 секунды, чтобы не обрезать последнее слово. Текст появится позже на те же 0,1 секунды.

Если у вас стоял 0, приложение один раз поднимет его до 100 мс. Другие значения не меняются. Вернуть 0 можно в разделе **Отладка** (Ctrl+Shift+D), настройка **Дополнительный буфер записи**. Больше приложение её не тронет.

### Вставка на Windows

- Скопированная картинка больше не должна вставляться вместо продиктованного текста. Она возвращается в буфер обмена через 0,4 секунды после вставки. Если нажать Ctrl+V раньше, вставится диктовка.
- После копирования картинки из Telegram вставка текста могла ждать несколько секунд. Теперь приложение готовит картинку, пока вы диктуете. На совсем короткой диктовке пауза ещё возможна.
- Если буфер обмена занят другой программой, приложение повторяет попытку вернуть прежнее содержимое.

### Остальное

- Окно настроек открывается крупнее, чтобы текст помещался целиком.
- Если речь не распознана, в **Истории** так и написано. Раньше там стояло сообщение об ошибке.
- Детектор речи загружается при запуске, чтобы не терялось начало первой диктовки.
- В русском интерфейсе окно и значок в трее называются «Клава», в остальных — Klava. Имена файлов и папок прежние.
- В мастере первого запуска появился наш маскот.

### Новая лицензия

Начиная с этой версии Клава распространяется под **GPL-3.0-or-later**, раньше была MIT. Пользоваться ей по-прежнему можно бесплатно, в том числе на работе. Если вы распространяете изменённую версию, её исходный код нужно открыть на тех же условиях. Прежние выпуски остаются под MIT, код Handy — тоже. Лицензия указана в разделе **О программе**, список сторонних компонентов лежит в папке программы: `resources/licenses/THIRD-PARTY.txt`.

## Changes in 0.10.3-4

### GigaAM is faster on Windows

**GigaAM v4** and **GigaAM Multilingual v2** (both variants, including ru+en) transcribe faster than in 0.10.3-3. On an RTX 5070 Ti, short dictations of up to 30 seconds are about 3.5 times faster with v4 and 5.5 times faster with Multilingual v2 ru+en; long recordings gain even more. On an i9-14900K processor both models are about 1.3 times faster; short dictations may gain less. The text of 41 test recordings matched the previous version. Your gain may differ on other hardware.

We measured Windows only. Speed on macOS and Linux was not measured.

### The end of the last word

Recording now continues for 0.1 seconds after you release the key, so the last word isn't cut off. The text appears 0.1 seconds later as well.

If your setting was 0, the app raises it to 100 ms once. Other values stay as they are. To go back to 0, open **Debug** (Ctrl+Shift+D) and change **Extra Recording Buffer**. The app won't touch it again.

### Pasting on Windows

- A copied picture should no longer be pasted instead of your dictation. It returns to the clipboard 0.4 seconds after the paste. If you press Ctrl+V sooner, you get the dictation.
- After copying a picture from Telegram, pasting text could wait for several seconds. The app now prepares the picture while you dictate. A very short dictation may still have to wait.
- If another program is holding the clipboard, the app retries restoring its previous contents.

### Also in this release

- The settings window opens larger, so the text fits.
- When no speech was recognized, **History** says so. Previously it showed an error message.
- The voice detector loads at startup, so the beginning of the first dictation isn't lost.
- The window and tray icon are named "Клава" in the Russian interface and "Klava" in all others. File and folder names are unchanged.
- First-run setup now features our own mascot.

### New license

Starting with this version, Klava is licensed under **GPL-3.0-or-later**; it was MIT before. It is still free to use, including at work. If you distribute a modified version, you must release its source code under the same terms. Earlier releases stay under MIT, and so does the Handy code. The license is shown in **About**; the list of third-party components is in the app folder: `resources/licenses/THIRD-PARTY.txt`.

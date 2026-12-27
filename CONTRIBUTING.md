# Contributing to klava-nevinovata

[Русская версия](CONTRIBUTING.ru.md)

klava-nevinovata is a fork of [Handy](https://github.com/cjpais/Handy) maintained by one person. It adds Russian dictation with English terms on top of Handy: punctuation through a transcription prompt, Whisper hallucination cleanup, a silence gate, GigaAM models including the RU+EN variant, and more reliable paste and hotkeys. Everything else comes from Handy.

## The short version

- **Bug reports and ideas are welcome** in [Issues](https://github.com/egsok/klava-nevinovata/issues/new/choose).
- **Code contributions are not accepted.** Pull requests are limited to the maintainer. This is not about the quality of anyone's code: reviewing and maintaining outside code costs more than a solo maintainer can spend. If you have a fix, describe the problem and the cause in an issue. That is the most useful contribution, and I may implement it myself and credit you.
- **No promises.** I read every issue, but I can't promise a fix, a feature or a timeline.
- **About AI.** I draft code and replies with AI agents and review everything before it's published. Reports written with AI help are welcome too, as long as you have checked the facts in them yourself.
- **Check whether it belongs to Handy first.** Most of the app is Handy's code, and Handy's maintainers can fix it for everyone.

## Is it klava-nevinovata or Handy?

Report it **here** if it is about:

- Russian punctuation, the transcription prompt or Custom Words with Whisper/Breeze;
- invented phrases on silence or noise, or speech being cut as silence;
- the GigaAM Multilingual v2 RU+EN model or GigaAM quality on Russian;
- paste reliability or hotkey problems that don't happen in Handy;
- klava-nevinovata's installer, updates, name, icons or design.

Report it **to Handy** if it also happens in the original Handy: general UI and settings, other models, keyboard shortcut mechanics, platform support, LLM post-processing, new features. Use [Handy's issue form](https://github.com/cjpais/Handy/issues/new/choose) for bugs and [Handy Ideas](https://github.com/cjpais/Handy/discussions/categories/ideas) for feature ideas.

**Not sure?** Report it here and pick "I haven't checked" in the form. I'll point you to Handy if needed. You don't have to install Handy to file a bug. On macOS, installing it next to klava-nevinovata can break the Accessibility permission.

## A good bug report

- app version (Settings → About) and OS;
- model and language selected;
- steps, what you expected, what happened;
- relevant lines from the log (the folder is under Settings → About → Log Directory; for a detailed log press `Ctrl+Shift+D` → Debug). Remove personal text before posting: logs and history may contain what you dictated.

## Security

Don't report vulnerabilities in a public issue. See [SECURITY.md](SECURITY.md).

## Forking and building

The code is licensed under GPL-3.0-or-later. You are free to fork it under the license terms and the rules for identifying modified versions in [NOTICE](NOTICE). Build instructions are in [BUILD.md](BUILD.md).

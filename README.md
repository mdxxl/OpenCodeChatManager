![OpenCode Chat Manager](assets/opencode-chat-manager-banner.png)

[English](#english) · [Русский](#русский)

## English

A native Rust app for managing local OpenCode sessions on Windows 10 and 11.

### Download and use

1. Download [OpenCodeChatManager.exe](https://github.com/mdxxl/OpenCodeChatManager/releases/latest/download/OpenCodeChatManager.exe) and run it. The app detects the installed OpenCode CLI. You can also select it under **Connection**.
2. Search your sessions, review archived or child sessions, and select what to delete. **Delete all chats** previews the full list, including archived sessions and entries hidden by search.
3. Finish any OpenCode tasks and close OpenCode before deleting. Review the affected sessions and type `DELETE` to confirm permanent deletion.

**Remove stale links** previews obsolete OpenCode Desktop 2.x tab entries. The app backs up affected tab records before removing them and preserves message drafts. Session deletion uses the OpenCode CLI.

### Build

Use stable Rust for Windows x64 and Visual Studio Build Tools with **Desktop development with C++**.

```powershell
cargo build --release --locked
cargo test --locked
```

The standalone executable is at `target\release\OpenCodeChatManager.exe`. Run it with `--demo` to try the interface with sample sessions.

## Русский

Нативное приложение на Rust для управления локальными сессиями OpenCode в Windows 10 и 11.

### Скачивание и запуск

1. Скачайте [OpenCodeChatManager.exe](https://github.com/mdxxl/OpenCodeChatManager/releases/latest/download/OpenCodeChatManager.exe) и запустите его. Менеджер определяет установленный OpenCode CLI. Указать путь вручную можно в разделе **«Подключение»**.
2. Найдите и отметьте нужные сессии, в том числе архивные или дочерние. **«Полная очистка»** показывает весь список, включая архив и скрытые поиском записи.
3. Перед удалением завершите задачи и закройте OpenCode. Проверьте список затронутых сессий и введите `УДАЛИТЬ` для подтверждения необратимого удаления.

**«Убрать старые ссылки»** показывает устаревшие записи вкладок OpenCode Desktop 2.x. Менеджер создаёт резервную копию записей перед очисткой и сохраняет черновики сообщений. Для удаления сессий используется OpenCode CLI.

### Сборка

Понадобятся стабильный Rust для Windows x64 и Visual Studio Build Tools с компонентом **«Разработка классических приложений на C++»**.

```powershell
cargo build --release --locked
cargo test --locked
```

Готовый файл находится по пути `target\release\OpenCodeChatManager.exe`. Параметр `--demo` открывает интерфейс с вымышленными сессиями.

## License / Лицензия

MIT. See [LICENSE](LICENSE) / MIT. См. [LICENSE](LICENSE).

Third-party notices: [THIRD_PARTY_NOTICES.txt](THIRD_PARTY_NOTICES.txt).

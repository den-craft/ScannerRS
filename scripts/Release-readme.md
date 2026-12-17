## Порядок выпуска Scanner RS

1. **Подними версию.** Например, для `0.1.4` обнови `Cargo.toml`, запись `scanner-rs` в `Cargo.lock`, версию `0.1.4.0` в `assets/ScannerRS.manifest` и добавь запись в `CHANGELOG.md`. Зафиксируй изменения и отправь коммит в `main`.

2. **Собери релиз с прежним публичным ключом.** Выполни из корня репозитория в PowerShell.

   ```powershell
   $env:SCANNER_RS_UPDATE_PUBLIC_KEY = (Get-Content .\assets\ScannerRS-minisign.pub)[1]
   cargo test --release --locked
   cargo build --release --locked
   ```

   Уже установленные версии проверяют подпись тем публичным ключом, который встроен в их EXE. Для следующих выпусков используй ту же пару ключей. [Проверка ключа в Scanner RS](src/update.rs#L96)

3. **Подпиши окончательный `target\release\ScannerRS.exe`.** Если используется Authenticode, поставь его подпись перед Minisign. Для `v0.1.4` передай Minisign доверенный комментарий `-t 'ScannerRS.exe v0.1.4'`. На этом компьютере закрытый ключ хранится в `%LOCALAPPDATA%\ScannerRS\Signing\minisign.key.dpapi`. Для `v0.1.3` я передал его установленному там Minisign через локальный именованный канал Windows. После любой пересборки создай новую подпись. [Документация Minisign](https://jedisct1.github.io/minisign/)

4. **Проверь подпись перед загрузкой.**

   ```powershell
   & "$env:LOCALAPPDATA\ScannerRS\Signing\bin\minisign.exe" -V `
     -m .\target\release\ScannerRS.exe `
     -x .\target\release\ScannerRS.exe.minisig `
     -p .\assets\ScannerRS-minisign.pub
   ```

   Проверка должна завершиться успешно и показать `Trusted comment: ScannerRS.exe v0.1.4`. Номер в комментарии должен совпадать с тегом. [Проверка подписи в Scanner RS](src/update.rs#L198)

5. **Опубликуй стабильный GitHub Release.** Создай черновик с тегом `v0.1.4` на коммите сборки, перенеси описание из `CHANGELOG.md` и прикрепи оба файла с точными именами `ScannerRS.exe` и `ScannerRS.exe.minisig`. Затем опубликуй выпуск без отметки *pre-release*. [Публикация релиза на GitHub](https://docs.github.com/en/repositories/releasing-projects-on-github/managing-releases-in-a-repository#creating-a-release)

6. **Проверь обновление с предыдущей версии.** Запусти копию `v0.1.3` из папки, доступной для записи, нажми «Обновить до 0.1.4» и после перезапуска проверь версию в окне «О программе».
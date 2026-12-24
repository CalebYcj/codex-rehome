# <img src="docs/assets/rehome-mark.svg" alt="" width="36" height="36"> Codex ReHome

[中文](README.md) · [English](README.en.md) · [![ReHome Desktop](https://img.shields.io/github/v/release/CalebYcj/codex-rehome?label=Desktop)](https://github.com/CalebYcj/codex-rehome/releases/latest)

Take your **project files, conversation history and Skills** to a new computer. ReHome Desktop saves the Codex Desktop content you select in one offline `.rehome` file. On the new machine, it restores project folders and reconnects chats to their projects.

Move from Windows to macOS, macOS to Windows, Windows to Windows or macOS to macOS. You can also back up your work before reinstalling your OS. Each package is a snapshot. The two computers do not sync automatically.

## Download and install

Install ReHome Desktop on both computers. Follow the link for your platform and look for the file ending shown below under **Assets**.

| Computer | Installer |
| --- | --- |
| Windows x64 | [Download for Windows](https://github.com/CalebYcj/codex-rehome/releases/latest) · `_x64-setup.exe` |
| Mac (Apple Silicon or Intel) | [Download for macOS](https://github.com/CalebYcj/codex-rehome/releases/latest) · `_universal.dmg` |

**Intel Mac compatibility (January 15, 2027):** ReHome’s universal installer still includes Intel support. OpenAI is ending official support for the ChatGPT desktop app, Codex CLI and IDE extension on Intel Macs. Existing installations are not scheduled to be disabled, but future compatibility is not guaranteed. Keep the original installation and data until migration is verified. [OpenAI’s notice](https://help.openai.com/en/articles/20001756-end-of-intel-mac-support-for-chatgpt-and-codex).

[Installation guide](docs/desktop-install.en.md) · [Release history](https://github.com/CalebYcj/codex-rehome/releases) · [Test coverage and known limitations](docs/validation-status.md)

The app opens in Chinese by default. Choose **English** from the top-right menu. ReHome Core and Codex Bridge are bundled with the app. For agent-assisted migration or batch backups, see the [Codex ReHome Skill](https://github.com/CalebYcj/codex-rehome-skill).

## Move in three steps

1. **Export on the old computer.** Save your work and open **Export** in ReHome. **Select the project to include your code.** Expand it to deselect any chats you want to leave behind. Choose any Skills and other content, then save the package outside the project folder.
2. **Transfer the file.** Copy the `.rehome` file using an external drive or a trusted private channel. Wait for the transfer to finish. The package can contain source code and private chats, so keep it out of public links and repositories.
3. **Import on the new computer.** Open Codex, sign in once and quit it completely. Choose **Import** in ReHome and open the package. If it includes projects, choose the **parent folder** where ReHome should create their directories. Review the full paths and any conflicts before confirming.

**Check your work before deleting anything.** Reopen Codex, find the original project, read an earlier message and send a new one in the same chat. Check that the project files are there too. Keep the package and original data until you have verified the move.

## What moves with you?

| Selection | What ReHome restores |
| --- | --- |
| Projects | Project folders and files, including local source code. ReHome updates the working paths for associated chats. |
| Conversations | Selected history, local indexes and project associations. Selecting only chats leaves source code behind. |
| Skills, plugins and generated images | Selected local files, including Skills from `.codex/skills` and `.agents/skills`. |

Sign in again on the new computer. ReHome excludes cookies, `.env` files, private keys, `.git`, `node_modules` and virtual environments by default. Back up your Git repository separately if you need commit history. You may also need to reinstall dependencies or system tools and reconnect external services.

## Common questions

**Can I split a large move into batches?**

Yes. Select the same project each time, choose a different group of chats and import each package into the same parent folder. ReHome skips unchanged project files. If the files account for most of the size, selecting fewer chats may make little difference. Leave room for staging, the package and restore backups.

**Why does ReHome ask for the original chat?**

A fork may still rely on earlier messages stored in its source chat. Choose **Select these source chats** to include them in the same package. Each batch needs its own source chats. If history is missing or inconsistent, use **Deselect blocked conversations** to move the rest first. Keep the originals on the old computer.

**What if my selection expires or verification fails?**

Use **Choose package again** for an expired package selection. If only the destination expired, use **Choose destination again**. If verification fails, check that the transfer finished, then copy or export the file again from the old computer.

**What if a project is missing or a chat will not open?**

Check the project path in the preview and the model provider configured on the new computer. Some Codex versions filter chats by `model_provider`. Open **History** in ReHome to find the import and its help options. Keep the package and backups. Avoid editing the database while Codex is running.

<details>
<summary>Package limits and compatibility</summary>

- ReHome reads plain `.jsonl` and compressed `.jsonl.zst` conversations. Segmented history requires verifiable sources and cutoffs. If an old package lacks history or project associations, export again from the original computer.
- There is no fixed total size limit for a package, ordinary project file or conversation. Parsing limits are 100,000 archive entries, a 4 MiB manifest, a 64 MiB checksum list, 64 MiB of combined planning summaries and bridge metadata, and 128 MiB per JSON record.
- Projects with matching names get separate directories under one parent folder. After switching operating systems, you may need to add workspace folders that were left out of the package.
- ReHome Desktop is in beta. Resuming a chat also depends on the destination Codex version and local setup.

</details>

## Troubleshooting and feedback

- **Ask Codex for help.** Open **View help**, review the text and choose **Copy for Codex**. Paste it into a new chat. Sending it shares the text, which may include local paths and error details, with your configured model provider. [Read the recovery guide](docs/support/agent-recovery-guide.en.md).
- **Report a problem.** Choose **Preview GitHub issue** and review the summary before submitting it on GitHub. It uses predefined failure categories and excludes local paths, raw errors and personal notes. When [filing an issue manually](https://github.com/CalebYcj/codex-rehome/issues/new), redact screenshots and leave out migration packages, chat contents and secrets.

ReHome contacts GitHub to check for updates and asks before installation. It does not automatically upload migration data. [Security](SECURITY.md) · [Desktop source](desktop/) · [MIT license](LICENSE)

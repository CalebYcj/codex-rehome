# <img src="docs/assets/rehome-mark.svg" alt="" width="36" height="36"> Codex ReHome

[中文](README.md) · [English](README.en.md) · [![ReHome Desktop](https://img.shields.io/github/v/release/CalebYcj/codex-rehome?label=Desktop)](https://github.com/CalebYcj/codex-rehome/releases/latest)

换电脑时，把 Codex Desktop 的**项目代码、历史对话和 Skills** 一起带走。ReHome Desktop 把你选中的内容打成一个 `.rehome` 文件，在新电脑上恢复项目目录和对话归属。

支持 Windows 和 macOS 之间双向迁移，也可以在相同系统间换机，或在重装系统前备份。迁移在本机完成，两台电脑不会自动同步。

## 下载与安装

两台电脑都要安装 ReHome Desktop。打开下方链接，在最新版本的 **Assets** 里按文件后缀选择。

| 电脑 | 安装包 |
| --- | --- |
| Windows x64 | [下载 Windows 版](https://github.com/CalebYcj/codex-rehome/releases/latest) · `_x64-setup.exe` |
| Mac（Apple Silicon 或 Intel） | [下载 macOS 版](https://github.com/CalebYcj/codex-rehome/releases/latest) · `_universal.dmg` |

**Intel Mac 兼容性提醒（2027 年 1 月 15 日）**：ReHome 的通用安装包仍包含 Intel 版本，但 OpenAI 将结束 Intel Mac 上 ChatGPT 桌面应用、Codex CLI 和 IDE 扩展的官方支持。现有安装预计不会被主动停用，后续兼容性不再有保证。迁移前请保留原机安装和数据。 [OpenAI 官方公告](https://help.openai.com/en/articles/20001756-end-of-intel-mac-support-for-chatgpt-and-codex)。

[安装说明](docs/desktop-install.md) · [版本记录](https://github.com/CalebYcj/codex-rehome/releases) · [验证范围与已知限制](docs/validation-status.md)

桌面版已内置 ReHome Core 和 Codex Bridge，可直接使用。想让 Agent 执行迁移或做批量备份，可以用 [Codex ReHome Skill](https://github.com/CalebYcj/codex-rehome-skill)。

## 三步换机

1. **在旧电脑导出。** 保存正在编辑的文件，打开 ReHome，选择「导出」。**要带走代码，请勾选项目。** 展开项目可以取消不需要的对话。选好 Skills 等内容后，把迁移包保存在项目目录外。
2. **把文件传到新电脑。** 用移动硬盘或可信的私人渠道复制 `.rehome` 文件。等传输完成再打开。包里可能有源码和聊天内容，请勿公开分享。
3. **在新电脑导入。** 先打开 Codex 并登录一次，再完全退出。打开 ReHome，选择「导入」并选中迁移包。如果包含项目，选择存放项目的**上级文件夹**。核对预览中的完整路径和冲突后，再确认导入。

**先验收，再清理。** 重新打开 Codex，找到原项目，查看旧消息，再在原对话里发一条消息。确认能接着聊、代码也在，再决定是否删除迁移包或旧电脑上的数据。

## 哪些内容会跟着走？

| 选中的内容 | 新电脑上会恢复什么 |
| --- | --- |
| 项目 | 项目文件和目录，包括本地源码。ReHome 会为各项目创建目录，并更新关联对话的工作路径。 |
| 对话 | 所选历史消息、本地索引和相关项目归属。只勾选对话不会带走代码。 |
| Skills、插件和生成图片 | 所选的本地文件，包括 `.codex/skills` 和 `.agents/skills` 中的技能。 |

登录凭据需要在新电脑上重新配置。默认排除 Cookies、`.env`、私钥、`.git`、`node_modules` 和虚拟环境等。需要 Git 提交历史时请另行备份仓库。项目运行所需的依赖、系统工具和外部服务授权也可能需要重新安装或配置。

## 常见问题

**包太大，可以分批搬吗？**

可以。同一项目每批都勾选项目，分批选对话，导入时选同一个上级文件夹。未变化的项目文件会跳过。如果大头是项目文件，少选几条对话对包大小帮助有限。请为暂存副本、迁移包和恢复备份留足空间。

**为什么还要勾选原对话？**

分叉对话可能只保存了部分消息，较早的历史仍在原对话里。点「勾选这些原对话」一起导出。分批时，每批都要包含所需的原对话。遇到缺失或冲突，可先取消选择受阻对话，迁移其余内容。保留旧电脑上的原文件。

**选包失效，或校验没有通过，怎么办？**

选包记录失效时，点「重新选择迁移包」即可。只有保存位置失效时，重新选择保存位置。若校验失败，先确认文件传完了，再从旧电脑重新复制或导出。

**导入后找不到项目，或者打开对话时报错？**

先核对预览里的项目路径，以及新电脑上 Codex 使用的模型服务。部分版本会按 `model_provider` 筛选对话。打开 ReHome 的「迁移记录」查看本次导入和求助入口。请保留迁移包与备份，避免直接修改运行中的 Codex 数据库。

<details>
<summary>查看大包限制与兼容性细节</summary>

- 支持普通 `.jsonl` 和压缩的 `.jsonl.zst` 会话。分段历史需要能核对来源和截断位置。旧包缺少的历史或项目归属信息，需要从旧电脑重新导出。
- 迁移包、普通项目文件和整条对话没有固定总大小上限。解析上限为 100,000 个归档条目、4 MiB 清单、64 MiB 校验列表、合计 64 MiB 规划摘要与对话桥接元数据，以及单条 JSON 记录 128 MiB。
- 同名项目会分开存放。当前只能统一选择上级文件夹。跨系统迁移时，额外工作区目录如果没有随包迁移，可能需要重新添加。
- ReHome Desktop 仍处于 Beta。旧对话能否继续使用也取决于目标 Codex 版本和本机环境。

</details>

## 排查与反馈

- **本机排查**　点「查看求助方案」，检查内容后用「复制给 Codex」，粘贴到新对话。内容可能包含本机路径和报错，发送后由你配置的模型服务处理。[查看排查指南](docs/support/agent-recovery-guide.zh-CN.md)
- **提交问题**　点「预览 GitHub 问题」，核对后再到 GitHub 提交。公开摘要用固定分类说明故障，排除本机路径、原始错误和补充描述。手动[提交 Issue](https://github.com/CalebYcj/codex-rehome/issues/new) 时也请先给截图打码，不要附上迁移包、聊天正文或密钥。

ReHome 会连接 GitHub 检查更新，安装前需你确认。迁移数据不会自动上传。[安全说明](SECURITY.md) · [桌面版源码](desktop/) · [MIT 许可证](LICENSE)

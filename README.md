# ClipShelf

ClipShelf 把收藏和剪贴板同步到同一个账号下的 Mac 和 Windows。剪贴板显示自动记录的文字、网址、图片及同步状态，也保留旧版手动发送的记录。收到的内容不会自动写入系统剪贴板。本机文件收藏只保存路径，不传文件本身，也不读取浏览器书签栏。

## 使用桌面端

在 macOS 装好 Xcode Command Line Tools，在 Windows 装好带 C++ 桌面开发工具的 Visual Studio Build Tools 和 WebView2。两端均需 Node.js、pnpm 和稳定版 Rust。在 `desktop` 下运行 `pnpm install --frozen-lockfile`，开发运行 `pnpm tauri dev`，打包运行 `pnpm tauri build`。macOS 生成 `.app`，Windows 生成 NSIS 安装包。

无需登录即可使用主界面、剪贴板、收藏和快捷搜索。需要跨设备同步时，在设置中连接飞牛账号。本机模式的数据和账号数据分别保存，不会自动合并或上传，退出账号后可继续使用原来的本机内容。Mac 首次连接局域网时需要允许 ClipShelf 使用本地网络。

默认用 Ctrl + Alt + V 打开剪贴板小窗，也可从 Mac 菜单栏、Windows 托盘或主窗口打开。在设置的键盘快捷键分组里，点当前键帽，按下新组合键，再保存。小窗可按类型、时间、使用状态和设备筛选。主窗口的剪贴板页和小窗都可以复制、编辑、置顶、收藏及删除记录。打开任一窗口时，其他 ClipShelf 窗口会隐藏并保留原状态。

按 Ctrl + Alt + R 或从菜单栏、托盘选择框选取字，在鼠标所在屏幕拖出矩形。松手后用随应用打包的 PP-OCRv6 tiny 在本机识别文字，并把结果直接复制到剪贴板。截图和识别结果不进入 ClipShelf 历史或同步。Esc 取消，空选区或没有文字时不改剪贴板。该功能需要 macOS 14 或更新版本，首次使用时需允许 ClipShelf 录制屏幕。可在键盘快捷键设置中更改或关闭快捷键。

Mac 和 Windows 的键盘快捷键设置把启动方式放在每个功能自己的行里。剪贴板、快捷收藏、框选取字可选普通快捷键或扩展热键，快捷搜索可选双按修饰键或扩展热键。保存后只启用当前选择，切回原方式可沿用先前的普通快捷键。录入扩展热键时依次按两颗键，Mac 用户保存后按提示授权辅助功能。使用时按住前缀至少 200 毫秒，再按第二颗键。只按前缀再松开仍会输入原键，命中的组合不会打进当前应用。

在设置的键盘快捷键分组中，点击快捷收藏的键帽或录入按钮，按下组合键后保存。清除快捷键再保存即可关闭。选中文字时收藏文字；确认没有选区时，Chrome 收藏当前网页。应用没有提供选区信息时不会改存书签，也不会模拟复制。Mac 需要辅助功能权限，读取 Chrome 标题和网址还需自动化权限。不用安装扩展。

同一页可以手动填写兼容 OpenAI 的接口地址、模型和密钥，保存后可测试连接。AI 整理默认关闭，不预填服务。开启后，ClipShelf 将选中的文字或可读取的公开正文发给模型生成标题、标签和摘要。读不到公开正文时，仅发送网页标题和域名生成标签，不生成摘要。AI 失败时仍保留原收藏。原文和网址不会被模型替换。密钥留在本机系统凭据库；摘要随收藏同步，需要先升级飞牛再更新桌面端。

Mac 上连续轻按两次 Option、Windows 上连续轻按两次 Alt 可打开快捷搜索。在设置中也可选 Control（Ctrl）或 Shift。首次使用全局双按需在 macOS 授予输入监控权限，不授权仍能从菜单栏或主窗口打开；Windows 也可从系统托盘打开。快捷搜索用方向键选择，回车执行所选操作，Esc 关闭。可关闭剪贴板搜索，不影响收藏、自动记录或同步。

快捷搜索在鼠标所在屏幕的可用区域按展开后的面板高度居中。快捷搜索和剪贴板中，可在输入框直接按 Windows 的 Alt 或 Mac 的 Option 加数字触发前十条结果，0 对应第十条。文字和图片复制到剪贴板，不自动粘贴；书签、文件、文件夹和命令分别打开默认浏览器、默认应用、文件管理器和本机终端。卡片显示记录时间、字符数或原图尺寸和 PNG 大小，悬停可预览。编辑剪贴板记录只影响本机。

书签、常用文本、图片、本机文件、文件夹和命令统一在收藏中管理，不随记录清空或过期。书签可手填图标图片网址，留空时从公开网页查找站点图标，不读取浏览器登录态。找不到图标时显示默认图标。PNG、JPEG 和 WebP 可由系统选图框直接导入收藏，不产生剪贴板记录。账号内的书签、文本或图片可设为仅本机可见；本机文件、文件夹和命令始终仅本机可见。账号内仅本机可见的收藏仍会上传飞牛保存。命令需要在本机保存后才能手动运行。本机文件和自定义图标网址同步需要升级飞牛。

主窗口的设置页可修改设备名、快捷键、列表密度、主题、开机自启和单张图片上限。图片上限默认 3 MB，可改为 5 MB，按实际编码的 PNG 大小计算。自动记录、自动同步和开机自启默认关闭。开启记录后，关闭窗口仍可继续记录，底部可暂停。自动同步只上传开关开启后新采集的记录，不补传旧记录。未登录时可本机记录，不上传。

本机采集的未置顶记录保留七天，飞牛上的自动同步副本保留一天。置顶只作用于本机。清空具有五秒撤销期，本机模式无需连接飞牛。清空只作用于确认时冻结的未置顶自动记录，不影响置顶、随后复制的新内容、收藏或旧版手动发送的记录。

## 部署服务端

在包含 `compose.yaml` 的目录运行下列命令。现有部署不要重生成 `.env`，否则密码不会与已初始化的 PostgreSQL 一致。

```sh
umask 077
test ! -e .env && printf 'CLIPSHELF_DB_PASSWORD=%s\n' "$(openssl rand -hex 32)" > .env
docker compose up -d --build --wait
curl -fsS http://127.0.0.1:8784/health
```

新飞牛部署位于 `/vol2/1000/docker/apps/ClipShelf`。当前使用 `compose.yaml` 与 `compose.publish.yaml`，在开发机先发布 .NET 程序，可省去在 NAS 拉取 SDK。更新时在项目根运行 `dotnet publish server/ClipShelf.Server.csproj -c Release -p:UseAppHost=false -o publish`，将 `server/Dockerfile.runtime` 复制为 `publish/Dockerfile`。传送 `publish` 到 NAS 的项目目录，在 NAS 运行 `docker compose -f compose.yaml -f compose.publish.yaml up -d --build --wait`。数据库只连 Compose 私网，数据使用独立卷 `clipshelf_database`。

服务不开放注册。用此命令创建账号，在终端输入密码并按回车，再按 Ctrl + D。此命令使用 stdin，不把密码作为命令参数。

```sh
docker compose exec -T api dotnet ClipShelf.Server.dll create-user your-account
```

## 同步与验收

ASP.NET Core 用 PostgreSQL 按账号锁定写入顺序。写入、回执和递增变更序号在同一事务提交。游标跟着已扫描的变更推进，返回的正文始终取同一账号当前可见版本。桌面端在同一个 SQLite 事务里应用变更并推进游标，离线先写本地。同步时先传队列再拉取。同一操作重试复用原请求和操作 ID，遇到冲突保留草稿，可选择采用服务端版本或重新提交。

`cargo test --manifest-path desktop/src-tauri/Cargo.toml` 验证本地队列、冲突、历史重放和过期显示。`tests/smoke.py` 用两个空白测试账号验证 HTTP 接口和真实 PostgreSQL。`tests/restore.sh` 在 NAS 部署目录运行，接受备份路径与测试账号，在独立的 PostgreSQL 容器里恢复备份并对比数据。

剪贴板历史使用独立的本机 SQLite 文件和服务端接口。先升级飞牛，再在两台电脑安装新版桌面端。旧版仍可同步原有文字，但不会显示图片。服务端限制单张 PNG 最大 5 MB；如使用反代，历史上传请求需容纳 8 MiB。`tests/history_smoke.py` 用两个空白测试账号验证设备来源、重试、清空范围、图片和旧接口兼容性。

`tests/favorites_visibility_smoke.py` 验证同账号双设备及旧客户端的收藏可见范围、离线编辑冲突和重新共享。仅本机可见的收藏在同一次安装重新登录后仍可找回；设备名称不参与可见范围判断。

`tests/favorite_summaries_smoke.py` 验证摘要同步、重试、冲突和旧客户端改动兼容性。用独立测试账号和 `CLIPSHELF_TEST_PASSWORD` 运行。

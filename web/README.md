# Desk 管理后台

## 源码与边界

本目录从 [vue-vben-admin v5.7.0](https://github.com/vbenjs/vue-vben-admin/tree/63a38dce49ba109f61607994e21ba921d8e970e9) 裁剪而来，保留了 [上游许可](LICENSE)。升级时按固定提交对照下列入口，不要整体覆盖应用。

- `apps/web-antd` 是唯一的应用。Vue 3、Vue Router、Pinia 和 Ant Design Vue 负责渲染。页面、中文布局、图标和登录流程已适配 Desk，首屏和操作页面无需外部字体、图标服务或 CDN。
- `packages/utils` 与 `packages/@core/base/shared` 保留 Vben 的前端路由生成器和树工具。`src/router/index.ts` 在本地声明页面，按后端角色生成菜单，并用同一份结果检查直接访问。服务端仍独立检查权限。
- `packages/stores` 将 Vben 访问状态缩减为当前用户、权限码、内存访问令牌和待完成退出标记。浏览器保管刷新 Cookie。跨标签页只存储和同步随机的登录标识或退出状态。轮换使用 Web Locks 排队。退出时断网会阻止本地恢复，网络恢复后点击「重试退出」完成服务端注销。
- `internal/tsconfig` 保留上游类型检查配置。使用 Vite 的 Vue 插件构建，不启用上游的模拟服务、文档站或其他 UI 套件。工作区的版本与 pnpm 锁文件一起提交。

## 构建与验证

在仓库根目录使用 Node.js 22.18 及以上的 22.x，或 Node.js 24.x，Corepack 和 pnpm 10.33.4。Make 默认使用 `corepack pnpm`。已有同版本的 pnpm 时可以传入 `PNPM=pnpm`。

```sh
make test-web
make build-server
make test-web-e2e
```

- `test-web` 做 Vue 类型检查及 Node 行为测试。浏览器验收还需要 OpenSSL 和 Chromium 或 Chrome。没有 Chrome 时可先执行 `make web-deps` 和 `(cd web && corepack pnpm exec playwright install chromium)`。
- `build-server` 用锁文件安装依赖，构建前端并同步到 `server/internal/webui/dist/`，再将页面和许可文件嵌入 `server/bin/desk-server`。该目录只存放自动生成的文件，构建时会清空。从干净源码仅运行 `go build` 时，后台页面返回 503 和构建提示，控制面接口仍可用。部署时分发含前端的服务端二进制及相应服务配置。许可文件位于 `/vben-license.txt` 和 `/third-party-licenses.txt`。
- `test-web-e2e` 重新构建后启动独立的临时 SQLite 实例和浏览器。证书、密码、设备公钥及测试会话均临时生成。测试只在隔离的浏览器上下文中接受本次本机自签名服务。两条已建立会话直接写入临时数据库，供筛选、断开及只读校验使用。设备协议及真实签票流程另见 `make test-control`。

## 本机开发代理

1. 在 `web/.certs/` 准备本机的 `cert.pem` 和 `key.pem`，证书需覆盖 `127.0.0.1`。不要提交私钥。
2. 按[根目录运行手册](../README.md)初始化一份独立的开发配置，使用自己的绝对数据路径。通过下列三项让开发服务在本机接受 Vite 的请求。

   ```yaml
   listen: 127.0.0.1:5667
   origin: https://127.0.0.1:5666
   tls: {enabled: false}
   ```

3. 启动该配置的 `desk-server serve` 后，在另一个终端执行 `make dev-web`，打开 [本地管理后台](https://127.0.0.1:5666)。浏览器经 HTTPS 访问 Vite，由它向本机 5667 端口代理 `/api` 并保留原始 Origin。生产部署直接访问服务端配置的 HTTPS 源。

## 数据与权限

概览可手动更新，页面可见时每 30 秒自动更新。用户、组、会话、操作日志使用服务端分页。用户与组的全文搜索、设备、令牌、授权策略和关联对象选择器需要汇集全部分页后在浏览器中筛选。大规模目录会增加加载时间，若要改用服务端搜索应同步扩展接口和跨页测试。历史会话与日志可直接填写 32 位对象 ID 查询，即使对象已经删除。

登录页支持 TOTP 首次绑定和后续验证。验证码挑战一次有效，失败后要重新输入密码。重置当前账号密码、角色或 TOTP 会使已有凭据失效。入网令牌明文只显示一次。审计员可以查阅各业务页面，不能写入或断开会话。系统设置仅对超级管理员开放，普通用户使用桌面客户端。

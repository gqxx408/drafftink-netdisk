# drafftink 校本网盘客户端 · UI 原型

深色 Nextcloud 风格的多页面静态原型，纯 HTML + CSS + 原生 JS，无框架、无构建、无外部依赖。

## 打开方式

直接用浏览器打开 `index.html` 即可（也可起本地静态服务）：

```bash
cd netdisk-ui
python3 -m http.server 8080
# 浏览 http://localhost:8080/
```

> 页面用 `<svg><use href="#i-xxx"/></svg>` 引用注入式图标 sprite，
> `file://` 下现代浏览器同样可用；若个别浏览器限制，用上面的 http 方式最稳。

## 页面清单

| 文件 | 内容 |
|---|---|
| `index.html` | 我的文件：三栏布局、列表/网格切换、多选、右键深链菜单、详情侧栏、拖拽上传 |
| `shared.html` | 共享：卡券验签链路（IM 文件卡 → id 验签 → cap=JWT → download-url）、撤销 |
| `recent.html` | 最近：按日期分组的活动时间线 |
| `trash.html` | 回收站：恢复 / 永久删除 / 保留期 |
| `activity.html` | 传输与活动：上传队列、EventEnvelope outbox、脱敏与幂等口径 |
| `preview.html` | ODF 预览：白纸试卷渲染、MathML 公式块、缩略图、版本历史、卡券与深链 |

公共资产：`assets/css/app.css`、`assets/js/icons.js`（SVG sprite）、
`assets/js/data.js`（模拟数据）、`assets/js/app.js`（交互）。

## 可交互点

- 列表 / 网格视图切换、单击选中、Ctrl 多选、全选、详情侧栏开关
- 右键文件 → 分享 / 重命名 / 发送到作业 / 插入到白板 / 作为试卷讲评 / 移到回收站
- 「签发卡券」弹窗：受众、权限、有效期 → 生成 `drafftink://` 深链与 jti
- 拖拽文件到文件区 → 上传队列进度动画 + 状态栏速率 + Toast
- 状态栏「传输队列」展开浮层；顶部搜索框过滤当前目录
- 页面间导航、Toast、模态、缩略图切换

## 与既有架构的对应

- 三栏是「定位 → 选择 → 执行」；组件纯展示，数据由宿主注入（与 `@drafftink/ui` 边界一致）
- 卡券链路对应协作图「链路 B」；outbox 对应「链路 C（跨产品消费未接通）」
- ODF 预览为纯前端解析 `content.xml` 的视觉模拟：**产品导出的 ODF 直接归档，不经 LibreOffice 重存**（重存会丢 MathML）
- 深链操作对应 `drafftink://` 协议；camera / drn 作为本地交接不链接中心契约

数据是原型模拟值，接入真实后端时把 `assets/js/data.js` 换成 Rust API 响应即可。

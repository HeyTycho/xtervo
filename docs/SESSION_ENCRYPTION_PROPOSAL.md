# Session v3 加密方案（调研提案，未实现）

状态：设计提案，不包含产品代码。当前 `restore_scrollback` / `autosave_scrollback`
写出的 session v3 仍是**明文**（文件权限 0600，含 `.bak`）。本提案目标是在不引入
启动阻塞弹窗、不依赖系统 keyring 的前提下，为 opt-in 用户提供基于现有 Vault 的
会话加密，并保持旧配置/旧快照兼容。

## 1. 约束与目标

- 默认关闭；只有显式开启 `session_encryption = "vault"`（或等价 opt-in）才加密。
- **不得**在启动阶段弹 Vault 解锁框，也不引入 Secret Service/keyring 阻塞依赖：
  启动时 Vault 仍按现有方式只是文件/状态探测，保持 Locked，不派生密钥。
- 复用现有 `crates/app/src/vault.rs`：Argon2id（m=19456,t=2,p=1）+ ChaCha20-Poly1305、
  0600 权限、原子写、KDF 参数上限、主密码/凭据不落日志。KDF 仍在后台线程
  （`VaultTask`），不占 UI。
- 不改变 session v3 内部 schema 与预算（每 leaf 512KiB 压缩 / 8MiB 解压、1M cells、
  32MiB 文件、32MiB 共享解码预算、布局/滚动历史语义）；加密只包在序列化后的
  session JSON 外层。
- 失败闭包（fail-closed）：加密开启后，Vault 锁定/不可用/写盘失败时**绝不静默
  降级写明文**；保留现有加密快照与 `.bak`，记录可读错误并跳过本轮写盘。

## 2. 密钥模型（推荐：Vault 包裹随机 DEK）

不在 session 文件里直接用主密码派生密钥，避免改主密码时重写整份历史：

1. `vault.enc` 增加一个只由 Vault 内部管理的 32 字节随机 **session DEK**
   （与其他凭据一样由主密码派生 key 经 ChaCha20-Poly1305 加密保存；对外只有
   “Vault 已解锁时取出/创建 DEK”的窄接口，不暴露主密码，不写日志）。
2. session 加密信封使用 ChaCha20-Poly1305(DEK, nonce, session_json)，AAD 覆盖
   完整头部（magic/version/算法/nonce/DEK 标识）。
3. 改主密码只重新包裹 `vault.enc` 里的 DEK，session 文件无需重写；若旧 Vault
   没有 DEK，首次解锁/开启加密时生成并原子写回 Vault（沿用 Vault 的 flock 与
   原子替换），失败则不启用 session 加密。

若希望更小改动，可退化为直接用 Vault 主密码派生 key 加密 session，但改主密码时
必须原子重加密 session 主文件与 `.bak`，且旧主密码丢失后快照不可恢复；因此推荐
DEK 包裹方案。

## 3. 文件格式与上限

建议文本信封（与 `vault.enc` 风格一致，便于损坏诊断），外层仍是 0600 原子写：

```text
XTERVO-SESSION-ENC 1
alg=chacha20poly1305
nonce=<base64 12B>
ciphertext=<base64(nonce 外的密文+tag)>
```

- 明文是现有 `SnapshotV2`（version=3）的 JSON；解密后仍走现有版本/预算/损坏容错。
- 先做文件大小 metadata/有界读取上限，再 base64 解码/解密：沿用
  `MAX_SESSION_FILE_BYTES=32MiB`，信封额外 base64 开销单独设硬上限（例如
  48MiB），超限直接拒绝并回退 `.bak`，不分配无界缓冲。
- 解密使用独立 nonce（每次写入随机），AEAD 认证失败统一报告“密码/密钥错误或
  文件损坏”，不泄露细节；`.bak` 也必须是同一加密信封格式。
- 保持现有“临时文件 + fsync + rename + 上一代 `.bak` + 父目录 fsync + 0600”流程；
  加密在写临时文件前完成，任何一步失败删除临时文件，旧主文件/`.bak` 不动。

## 4. 启动顺序与 Locked Vault

现状：启动先读 session 决定 `auto_restore`，Vault 仅 `open_default()` 得到
Locked/Uninitialized/Unlocked 状态，不会阻塞解锁。加密后：

1. `session::load_v2()` 先探测文件头（或允许格式），不把加密信封误判为损坏：
   - 明文 v1/v2/v3：照旧读取（向后兼容；用户尚未迁移）。
   - 加密信封 + Vault 已解锁（例如测试/显式注入）：后台或启动路径解密并恢复。
   - 加密信封 + Vault 锁定/未初始化：返回 `Locked` 状态，**不弹窗、不阻塞**；
     本次按“无可用快照”回退新 Tab/默认窗口，日志明确
     `[session] 会话已加密但 Vault 未解锁，跳过自动恢复`。
2. 用户在 Settings → Vault 解锁后（现有 `VaultTask` 后台 KDF，UI 不阻塞），
   后续写盘立即可用；可选提供非阻塞的“恢复已加密会话”提示（后续增强，不放进
   首版，避免启动状态机复杂化）。
3. 自动恢复开启且会话加密开启时，用户需要先在本次运行中解锁 Vault；否则
   `--restore`/启动恢复无法读取（与“启动不弹密码框”的约束一致，文档明示）。
4. 手动 Restart Session 是用户主动操作：若加密开启且 Vault 锁定，取消重启并提示
   先在 Vault 解锁（仍可只保存布局？首版建议整份不写，避免混合明文/密文）。

## 5. 迁移与原子写

- 配置新增 additive 字段（建议 `session_encryption: String` 默认 `"off"`，
  可选 `"vault"`；旧配置 serde default 补 `"off"`；serialized/normalized）。
- 开启 `"vault"` 时：
  - Vault 未解锁/未初始化：拒绝开启或保持 `"off"` 并提示先设置/解锁 Vault（不
    自动改用户配置；界面明确状态）。
  - 首次从明文迁移：读取当前明文 session（校验/预算通过）→ 用 DEK 加密 → 写
    加密 `.tmp` + fsync → 旋转/生成加密 `.bak` → rename 主文件 → fsync 目录；
    成功后删除/覆盖遗留明文 `.bak` 与 `.tmp`，避免磁盘残留明文历史；失败则保留
    原明文快照并记录错误，配置不半启用。
- 关闭加密：需要显式确认；首版可仅允许写明文（老加密快照保留为 `.bak` 不自动
  解密覆盖）或要求先解锁 Vault 原子解密迁移；不能出现“以为关了加密结果仍读不到、
  或以为开了加密却回退明文”的静默状态。
- 与 scrollback autosave 的关系：周期后台 worker 在写盘前检查 Vault 已解锁并
  取 DEK/加密引擎（不把主密码或明文密钥送进后台日志）；若运行中用户锁定 Vault，
  在途快照写盘按失败/跳过处理并保留旧加密文件，下一轮等解锁后再写。现有
  generation/写锁/捕获槽位机制不变。

## 6. 失败回退矩阵

| 场景 | 行为 |
|---|---|
| 启动时加密快照 + Vault 锁定 | 不弹窗、不阻塞；日志提示，回退新 Tab/默认布局；旧加密文件与 `.bak` 不动 |
| 启动时加密快照损坏 | 尝试 `.bak`；都失败/无法认证则回退新布局，不 panic |
| Vault 密码错误/文件损坏 | 现有 Vault 错误处理；session 不解密、不覆盖 |
| 自动/周期保存时 Vault 锁定或加密失败 | 跳过写盘，可读日志；旧主文件/`.bak` 保持原样；**不写明文** |
| ENOSPC/权限失败 | 沿用 session 原子写失败路径：清理 tmp，旧文件/`.bak` 不变，不紧循环重试 |
| 改主密码 | 仅重新包裹 Vault 内的 DEK；session 文件无需重写（若用退化直派生方案则原子重加密主/`.bak`） |
| 未知信封版本/算法 | 当损坏拒绝读取并回退 `.bak`，保留原文件不覆盖 |

## 7. 验证计划（后续实现时）

- 单测：信封 roundtrip、nonce 每次不同、篡改密文/头部/截断均拒绝、大小上限在
  base64/解密前生效、正确/错误主密码、Vault DEK 原子创建与改密码重包裹。
- 失败注入：Vault Locked 时启动不阻塞且不恢复；周期 autosave Vault 被锁后跳过
  写盘且旧加密文件/`.bak` 字节不变；明文→加密迁移中途失败保留明文且无 tmp；
  迁移成功后磁盘不残留明文 `.bak`。
- e2e（隔离 XDG/Xvfb）：开启 Vault+加密 → 写历史/退出 → 重启（先不解锁）日志
  明确跳过恢复、无密码框阻塞 → 解锁后手动 Restart/退出写加密快照 → 再启动恢复
  scrollback；关闭加密/旧明文 v3 快照仍可读。
- 文档：README/隐私说明与 Settings 文案明确“默认明文、opt-in 加密、启动不弹
  密码框、锁定 Vault 时不会静默回退明文”。

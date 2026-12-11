# 发布签名公钥

维护者在这里放**公钥**（ASCII-armored），供用户固定后验证 release：

```bash
gpg --armor --export <签名指纹> > packaging/keys/release-signing-key.asc
gpg --fingerprint <签名指纹>
```

- **只提交公钥**；私钥（`--export-secret-keys`）只能进 GitHub Actions
  secret `XTERVO_GPG_PRIVATE_KEY` 或维护者本地 keyring，绝不能进仓库。
- 公钥可以安全公开，但仍应在发布说明/文档中公布 40 位指纹，用户用
  `XTERVO_GPG_FINGERPRINT` 固定，避免只信任“从同一 release 下载的公钥”。
- 更换 key 时保留旧公钥（用户可能仍在验证旧版本），并在 release notes
  说明新指纹。

完整流程见 [`docs/RELEASING.md` §4.6](../../docs/RELEASING.md#46-可选发布签名gpg-detached)。

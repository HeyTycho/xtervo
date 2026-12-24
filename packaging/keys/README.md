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

## APT 仓库签名

`scripts/build_apt_repo.sh` 支持用 `XTERVO_APT_GPG_KEY`（key id/指纹/邮箱）或
`XTERVO_APT_GPG_FINGERPRINT`（40 位十六进制指纹）签名 APT `Release`，生成
`Release.gpg` 与 `InRelease`；`XTERVO_GPG_HOMEDIR` / `XTERVO_GPG_PASSPHRASE`
与发布校验签名相同。建议使用独立 key 或严格保护的发布 key：

- 只把公钥提交到仓库（例如 `packaging/keys/apt-repo-signing-key.asc`），并在
  release notes/用户文档公布指纹，让用户把公钥装到 `/etc/apt/keyrings/` 后用
  `signed-by=` 固定；
- 私钥只放维护者 keyring 或 CI secret，绝不提交；
- 当前仓库**没有真实 APT 签名 key、HTTPS 托管或上传脚本**；本地测试只用
  临时生成的 key（见 `scripts/test_apt_repo.sh`）。

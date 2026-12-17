# 作品保护与免费取证（0 元证据链）

> 不是法律意见；涉及诉讼、专利布局、公司资产归属时，请咨询执业律师/知识产权代理人。
> 目标：用 **0 元** 工具把“**谁、在什么时间、创作了什么内容、内容有没有被改**”固定成可验证证据链。

## 1. 先明确：著作权自动产生，但要能证明

- 中国及《伯尔尼公约》成员国的著作权在作品**创作完成时自动产生**，登记不是取得权利的前提；但纠纷中需要证明权属、接触/抄袭可能性和时间。
- 免费方案能显著增强证明力，但 **免费可信时间戳 != 公证/官方登记**；重大商业项目或已发生纠纷时，再视价值选择版权登记、公证或司法区块链存证。
- **专利/商标**不能靠 0 元方案替代；公开代码/设计可能破坏专利新颖性，也可能让技术方案不再是商业秘密。公开前想清楚策略。
- **AI 辅助创作**：保留需求、prompt、候选方案、人工筛选与修改记录；AI 生成部分的版权认定因法域和独创性而异，重要资产请让律师评估。

## 2. 仓库里已配置的东西

| 文件 | 作用 |
|---|---|
| `LICENSE` | GPL-3.0-only 授权文本 |
| `COPYRIGHT` | 版权归属、项目地址、联系身份；**做版权登记/维权前，把 `HeyTycho / xtervo contributors` 改成身份证或营业执照上的真实姓名/公司全称，并在所有版本保持一致** |
| `NOTICE` | 版权/许可/第三方权利汇总声明 |
| `scripts/evidence_bundle.sh` | 生成/校验证据包：`source.bundle`（完整 git 历史）、`source.tar.gz`（当前 commit 源码快照）、`MANIFEST.txt`、`SHA256SUMS`，可选 GPG 签名 + OpenTimestamps 免费比特币时间戳 |

## 3. 立刻做的 0 元动作

### 3.1 固定作者身份

1. 编辑 `COPYRIGHT`，把权利人改成你的真实姓名/公司全称（与官方登记、合同一致）。
2. 配置 Git 提交身份（不要再用 `dsh@local` 这类无法关联真实身份的邮箱）：

```bash
git config --global user.name   "你的真实姓名"
git config --global user.email  "你的常用邮箱"
```

3. 合作/外包/受雇场景：事前用书面合同/邮件/聊天文字明确“成果著作权归谁、是否保密、能否开源”；保留沟通原始记录。

### 3.2 给 Git commit/tag 签名（免费）

推荐 GPG（法院/平台验证都通用）：

```bash
# 生成密钥（交互式；务必设置口令并备份私钥/吊销证书）
gpg --full-generate-key

# 查看 key id 并配置 git
gpg --list-secret-keys --keyid-format=long
git config --global user.signingkey <KEY_ID>
git config --global commit.gpgsign true
git config --global tag.gpgsign true

# 以后每个版本 tag 都签名（annotated + signed）
git tag -s v0.7.4 -m "xtervo v0.7.4"
git verify-tag v0.7.4
git verify-commit HEAD
```

不想用 GPG 也可以用 SSH 签名（`git config gpg.format ssh` + `user.signingkey ~/.ssh/id_ed25519.pub`），但 GPG 的跨平台/长期验证更通用。**私钥绝不进仓库/聊天记录**；导出加密备份放离线介质。

> 过去的 unsigned commit 无法事后补签成“当时签的”；从今天起每个版本 tag 签名，并用下面的证据包 + 时间戳固定已有历史。

### 3.3 每个正式版本生成证据包（免费）

先安装免费的 OpenTimestamps 客户端（需要 Python 3）：

```bash
pipx install opentimestamps-client    # 或 pip install --user opentimestamps-client
# 验证: ots --help
```

然后生成证据包（在仓库根目录）：

```bash
# 建议发版/交付前先 commit，确保工作区干净
./scripts/evidence_bundle.sh create \
  --sign \
  --stamp \
  --extra dist/xtervo-0.7.3-linux-x86_64.tar.gz \
  --extra dist/xtervo_0.7.3-1_amd64.deb \
  --extra promo/wallpapers/xtervo-deep-current-1920x1080.png
```

- 默认输出到 `dist/evidence/<label>-<UTC时间>/`；不包含在 Git 里。
- 没有 GPG key 时去掉 `--sign`；没有安装 `ots` 时去掉 `--stamp`。
- 首次 `ots stamp` 只是把哈希提交到 OpenTimestamps 的聚合服务；**等比特币区块确认后**在同一目录执行：

```bash
ots upgrade SHA256SUMS.ots
ots verify  SHA256SUMS.ots
```

- 证据包里有完整 `source.bundle`（`git clone source.bundle` 可还原全部历史）、当前提交源码 tar.gz、版本/commit/时间清单和 `SHA256SUMS`。
- **把整个目录原样备份**：至少一份离线盘 + 一份异地/云盘；不要只留时间戳文件而丢掉原始文件。

### 3.4 随时校验

```bash
./scripts/evidence_bundle.sh verify dist/evidence/<时间戳>
```

校验内容：`sha256sum -c SHA256SUMS`、`git bundle verify source.bundle`、若有 `.asc` 则 `gpg --verify`，若有 `.ots` 则 `ots verify`。任何一项失败都会非 0 退出。

### 3.5 每次关键的“公开/交付”动作

- 公开版本：GitHub/Gitee 打 signed tag + 发布 Release（平台保留提交/上传时间）；同时在 Release 附件或 README 记录版本、commit、SHA256。
- 私密项目：不要把源码推到公共仓库；用私有仓库 + 签名提交 + 证据包 + NDA。
- 设计稿/壁纸/图标/文档：单独算哈希（`sha256sum`）并纳入同一个证据包；保留 PSD/Figma/SVG/源文件，不要只留导出图。
- 每次修改原始文件前先复制快照；**不要覆盖最早版本**。

## 4. 免费/低成本的官方途径

- **计算机软件著作权登记**：官方登记按规定不收取登记费（以中国版权保护中心最新公告为准），可自行网上提交；证书是权属初步证据，但审查周期较长。准备源程序鉴别材料（通常前/后各 30 页）和说明书。
- **作品自愿登记**：各地版权局政策不同，部分地区免费或低收费；先查当地版权局官网/电话咨询，避免一开始就找收费代理。
- **可信时间戳/区块链存证/公证**：免费 OpenTimestamps 适合日常低成本留痕；如果已经发生侵权或准备诉讼，可再找国内法院认可的时间戳机构/公证处/司法区块链做更强的存证（通常收费）。**付费不是必须，但重要纠纷时更省心。**

## 5. 容易踩的坑

- ❌ 只发一封邮件给自己/传网盘就认为万无一失：单方证据证明力弱；要 **原始文件 + 哈希 + 第三方时间锚 + 备份链**。
- ❌ 只截图不留源文件、反复覆盖原文件、修改元数据。
- ❌ 用网名/临时邮箱提交，无法把仓库和真实身份对应起来。
- ❌ 把核心算法/商业秘密公开到 GitHub 后再想保密：公开即失去商业秘密；想申请专利也必须先申请再公开。
- ❌ 免费方案声称“等同公证”：它是辅助证据；是否采纳由法院/审查员根据完整证据链判断。
- ❌ 合作者/外包未约定权属：代码是谁写的、钱谁付的、成果归谁要提前写清楚。

## 6. 一分钟检查清单

- [ ] `COPYRIGHT` 已改为真实姓名/公司全称，`NOTICE`/`LICENSE` 齐全
- [ ] Git 身份已是真实/长期邮箱，未来 commit/tag 使用 GPG/SSH 签名
- [ ] 发布/交付版本生成了 `dist/evidence/...` 证据包
- [ ] `SHA256SUMS.ots` 已 `upgrade` 并 `verify` 通过
- [ ] 证据包已复制到离线盘 + 异地/云盘
- [ ] 合作/外包/受雇有书面权属约定，核心项目按需做官方登记/专利布局

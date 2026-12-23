# yadori-plugin-modile

[Yadori](https://github.com/kurosiko/yadori) 向けの **複数 Moodle サイト対応** WASM Component（`wasm32-wasip2`）プラグインです（[ADR-0010](https://github.com/kurosiko/yadori/blob/develop/docs/adr/0010-external-plugin-repositories.md)）。

## 特徴（`v0.2.0`）

- **最大 4 つの Moodle サイトを 1 プラグインで統合**（`primary`、`site_2`、`site_3`、`site_4`）
  - サイトごとに独立した `base_url`、`alias`、`service`（未指定時は `moodle_mobile_app`）、および書き込み専用 `secrets` スロットを保持
  - 既存の単一サイト設定（`base_url` のみ）とも後方互換
- **24 ツール**（読み取り 16 / 書き込み 8）
  - **サイト一覧（読み取り・ローカル完結）**: `list_sites`（秘密情報・URL パス非公開）
  - **読み取り 15（`default_policy: allow`）**:
    `get_site_info`, `list_courses`, `get_timeline_courses`, `get_course_contents`, `list_course_materials`, `list_assignments`, `get_assignment_status`, `get_grades`, `list_quizzes`, `get_quiz_access_info`, `list_quiz_attempts`, `get_quiz_attempt_review`, `list_feedbacks`, `list_choices`, `get_choice_options`
  - **書き込み・提出 8（`default_policy: ask`）**:
    `save_assignment_draft`, `submit_assignment`, `upload_assignment_file`, `start_quiz_attempt`, `save_quiz_answers`, `finish_quiz_attempt`, `submit_choice`, `submit_feedback_page`
  - すべての Moodle ツールは任意の `site` 引数（エイリアスまたは `primary` / `site_1` / `site_2` / `site_3` / `site_4`）を受け付けます。省略時は `default_site`（未指定なら先頭の設定済みサイト）を使います。
- **トークン期限切れ時の自動再取得**（`yadori-plugin-sdk::auth`）
  - 対象スロットの `*_moodle_token` が拒否され、同スロットの `username` / `password` が設定されている場合、メモリ上でのみ `login/token.php` を呼び 1 回だけリトライ
  - 書き込み系ツールは `webservice_access_exception`（処理実行前の認証拒否）でのみリトライし、二重送信を防止

## ビルド・署名・パッケージ化

### 前提

- Rust（`rustup target add wasm32-wasip2`）
- `yadori` CLI（`cargo run -p yadori-cli -- ...` でも可）
- 署名鍵（初回のみ `yadori keygen dev.key`、**git 管理外**）

### パッケージ作成（複数ホスト対応）

`scripts/pack.sh` は `manifest.json` の `permissions.network` だけを差し替えて一時領域で署名・検査します（実ドメインをリポジトリに書き込まない）。

```bash
# 複数ホストを明示指定（または *.example.edu のような単一ラベルワイルドカード）
./scripts/pack.sh \
  --host moodle-a.example.edu \
  --host moodle-b.example.edu \
  --key /path/to/modile-dev.key \
  --out ./modile.yadori

# ~/.config/modile/modile.toml 内の HTTPS ホストを非表示のまま自動抽出
./scripts/pack.sh \
  --from-modile-toml \
  --key /path/to/modile-dev.key \
  --out ./modile.yadori
```

> [!IMPORTANT]
> 更新版を作るときは**同じ署名鍵**を使ってください。鍵が変わると端末側の TOFU 検査で警告が出ます。

## Yadori への導入と設定

1. `modile.yadori` を端末へ配置します（例: `adb push modile.yadori /sdcard/Download/modile.yadori`）。
2. Yadori の **Plugins** → **Install / Update (.yadori)** から選択し、Network / Storage 権限と発行者指紋を確認して **Install** をタップします。
3. **Plugins** → **Modile** の **Configuration** を設定します。
   - **Site 1（`primary`）**: `Primary Moodle URL (Site 1)`（必要なら `Primary site alias` / `Primary Web Service shortname`）
   - **Site 2〜4（任意）**: `Moodle Site 2` / `3` / `4` セクションの `base_url`（必要なら `alias` / `service`）
   - **既定サイト（任意）**: `Default site alias or slot`
   - ※ `service` 短縮名欄は通常空欄のまま（`moodle_mobile_app` が使われます）。URL は入れないでください。
4. **Secrets** に、利用する各スロットの認証情報だけを入力します。
   - Site 1: `moodle_token` / `moodle_username` / `moodle_password`
   - Site 2: `site_2_moodle_token` / `site_2_moodle_username` / `site_2_moodle_password`
   - Site 3: `site_3_moodle_token` / `site_3_moodle_username` / `site_3_moodle_password`
   - Site 4: `site_4_moodle_token` / `site_4_moodle_username` / `site_4_moodle_password`

## AI クライアントからの呼び出し例

- まず `modile__list_sites` で設定済みサイトの `slot`・`alias`・`host`・`auth_mode` を確認できます。
- サイトを切り替えて呼ぶ例: `modile__get_site_info({ "site": "lab" })`
- 特定サイトで `get_timeline_courses` が無効化されている場合は、`get_site_info` → `list_courses` → `list_assignments` / `list_quizzes` の順で取得できます。

## テスト

```bash
cargo fmt --all --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --locked --release --target wasm32-wasip2
```

GitHub Actions（`.github/workflows/ci.yml`）は無料枠消費を避けるため `workflow_dispatch` のみにしています。

## セキュリティ

- トークン・パスワードはプラグイン KV（非暗号化 BLOB）へ保存せず、エラー文・ログ・`list_sites` 応答にも含めません。
- `permissions.network` に登録された HTTPS ホスト以外への通信は Yadori の Egress Guard で遮断されます。
- `notifications` は未使用のため無効（`false`）とし、`notify` は import しません。

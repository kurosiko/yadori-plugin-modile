# yadori-plugin-modile

[Yadori](https://github.com/kurosiko/yadori) 向けの **複数 Moodle サイト対応** WASM Component（`wasm32-wasip2`）プラグインです（[ADR-0010](https://github.com/kurosiko/yadori/blob/develop/docs/adr/0010-external-plugin-repositories.md)）。

## 特徴（`v0.4.0`）

- **最大 4 つの Moodle サイトを 1 プラグインで統合**（`primary`、`site_2`、`site_3`、`site_4`）
  - サイトごとに独立した `base_url`、`alias`、`service`（未指定時は `moodle_mobile_app`）、および書き込み専用 `secrets` スロットを保持
  - 既存の単一サイト設定（`base_url` のみ）とも後方互換
- **全 812 ツール**（既定で許可 352 / 要確認 460）
- **Moodle 5.3.2 標準の Web サービス関数 760 件に専用ツールを 1 つずつ用意**（既定で許可 312 / 要確認 448）
- **従来の 52 ツール**（読み取り 40 / 書き込み 12）
  - **サイト・対応機能（読み取り）**: `list_sites`（ローカル完結・秘密情報/URL パス非公開）, `get_site_info`, `get_capabilities`
  - **コース・教材・検索（読み取り）**: `list_courses`（`user_id` 省略可）, `get_timeline_courses`, `get_courses_by_field`, `get_course_contents`, `list_course_materials`（`file_types` / `name_contains` 絞り込み対応）, `get_course_material_content`（同一ホスト限定でテキスト / 画像 / 小型バイナリを取得）, `search_course_contents`, `get_enrolled_users`, `get_users_by_field`, `get_course_completion`, `list_legacy_surveys`
  - **活動・締切・カレンダー（読み取り）**: `list_activities`, `list_upcoming_deadlines`（`all_sites: true` で全設定サイトを横断集計）, `list_calendar_events`
  - **課題・成績（読み取り）**: `list_assignments`, `get_assignment_status`, `list_submission_files`（トークン付き URL を除去）, `get_grades`, `get_grade_items`（学生向け）, `get_grades_overview`（学生向け）
  - **小テスト（読み取り）**: `list_quizzes`, `get_quiz_access_info`, `inspect_quiz`, `list_quiz_attempts`（`user_id` 省略可）, `get_quiz_attempt_data`（HTML から問題文・入力欄・`sequencecheck`・`revision` を抽出）, `get_quiz_attempt_summary`, `get_quiz_attempt_review`
  - **フィードバック・投票（読み取り）**: `list_feedbacks`, `get_feedback_access_info`, `get_feedback_page`（`suggested_response_names` / `revision` 付き）, `list_choices`, `get_choice_options`
  - **フォーラム・通知・メッセージ（読み取り）**: `list_forums`, `list_forum_discussions`, `get_forum_discussion_posts`, `list_notifications`, `list_messages`
  - **書き込み・提出 12（`default_policy: ask`）**:
    `save_assignment_draft`, `submit_assignment`, `upload_assignment_file`, `save_assignment_grade`, `view_quiz`, `start_quiz_attempt`, `save_quiz_answers`, `finish_quiz_attempt`, `start_feedback`, `submit_feedback_page`, `submit_choice`, `send_message`
  - すべての Moodle ツールは任意の `site` 引数（エイリアスまたは `primary` / `site_1` / `site_2` / `site_3` / `site_4`）を受け付けます。省略時は `default_site`（未指定なら先頭の設定済みサイト）を使います。
- **トークン期限切れ時の自動再取得**（`yadori-plugin-sdk::auth`）
  - 対象スロットの `*_moodle_token` が拒否され、同スロットの `username` / `password` が設定されている場合、メモリ上でのみ `login/token.php` を呼び 1 回だけリトライ
  - 書き込み系ツールは `webservice_access_exception`（処理実行前の認証拒否）でのみリトライし、二重送信を防止

## API ごとの専用ツール

`get_capabilities` に `{"site":"primary","include_functions":true}` を渡すと、`functions` にサイトが返した関数名、`api_tools` にそのうち専用ツールがある関数とツール名の対応が入ります。39 文字を超える関数名はツール名を短縮しています。

引数は各ツールに直接渡します。呼び出す関数は固定です。次の例では Yadori の公開名に付く `modile__` を省略しています。

| 専用ツール | 引数の例 | 操作 |
|---|---|---|
| `core_course_get_courses` | `{"options":{"ids":[42]}}` | コース 42 を取得 |
| `core_course_get_contents` | `{"site":"site_2","courseid":42}` | サイト 2 のコース内容を取得 |
| `mod_forum_add_discussion` | `{"forumid":7,"subject":"連絡","message":"次回の日程について"}` | フォーラムへ新規投稿（要確認） |
| `core_message_send_instant_messages` | `{"messages":[{"touserid":8,"text":"こんにちは"}]}` | メッセージを送信（要確認） |

各ツールの入力スキーマに従って JSON で指定してください。未指定の任意項目には Moodle 側の既定値が適用されます。空配列と空オブジェクトはフォーム送信時に省略されます。専用ツールは API の応答を JSON で返します。教材の整形や複数サイトの集約には従来のツールを利用できます。

実行可能な範囲は各サイトのバージョン、サービス設定、トークン、ユーザー権限に依存します。大学独自の追加関数は標準カタログに含まれません。更新・削除・提出などは既定で確認対象です。読み取り指定でも状態変更や機密情報の取得があり得るため、自動許可は取得・検索系の一部に限定しています。

### 開発者向けの定義更新

通常の Rust ビルドでは PHP や Moodle は不要です。定義を更新するときは、標準構成でインストール済みの Moodle 5.3.2 の検証環境で次を実行します。

```bash
php scripts/generate_api.php /path/to/moodle/config.php
cargo test --locked
```

`external_functions` と `external_api::external_function_info` から、[専用ツールの定義](src/api_catalog.in) と [マニフェスト](manifest.json) の専用ツール部分を再生成します。バージョン変更時は短縮名、権限、件数とテストを確認してください。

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
3. **Plugins → Modile → Moodle サイト** で **サイトを追加** をタップします。Moodle のトップページの HTTPS URL を入力し、必要なら「大学」「研究室」など重複しない呼び名を付けます。
4. 認証方法を選び、**トークン** ならトークンを、**パスワード** ならユーザー名とパスワードを入力して **保存** します。トークンが切れたときに自動で再取得するには **両方** を選びます。サービス短縮名は **詳細設定** にあり、通常は空欄で使えます。
5. 2 件目以降も **サイトを追加** から登録します。普段使うサイトを変更するには、そのサイトを開き **既定のサイトにする** を選択して保存します。

**認証情報あり** は端末に情報が保存されていることを表します。接続は `get_site_info` で確認してください。編集時に空欄にした認証情報は維持されます。**詳細設定 → サイトを外す** でも認証情報は端末に残るため、同じ枠に別の URL を登録する場合は保存先と認証情報を確認してください。

### 旧バージョンの Yadori で設定する場合

**Configuration** にサイトごとの Moodle URL を入力し、**Secrets** で同じ番号のトークン、またはユーザー名とパスワードを登録します。**既定のサイト** は空欄なら先頭の設定済みサイトが使われます。別のサイトを使うには呼び名か `site_2` などの識別子を入力します。

## AI クライアントからの呼び出し例

- まず `modile__list_sites` で設定済みサイトの `slot`・`alias`・`host`・`auth_mode` を確認できます。
- サイトを切り替えて呼ぶ例: `modile__get_site_info({ "site": "lab" })`
- 全サイトの締切を横断集計する例: `modile__list_upcoming_deadlines({ "all_sites": true })`
- 小テスト受験手順の例: `inspect_quiz` → `start_quiz_attempt` → `get_quiz_attempt_data`（問題文・入力欄・`sequencecheck` を取得）→ `save_quiz_answers` → `get_quiz_attempt_summary` → `finish_quiz_attempt`
- 特定サイトで `get_timeline_courses` や `get_grades` が無効化されている場合は、`list_courses` / `get_grade_items` / `get_grades_overview` を使えます。

## テスト

```bash
cargo fmt --all --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --locked --release --target wasm32-wasip2
```

GitHub Actions（`.github/workflows/ci.yml`）は `push`（`main`）・`pull_request`・`workflow_dispatch` で実行され、`rust-toolchain.toml`（`1.100.1`）と [Rust Forge](https://github.com/0xtlt/forge)（`rforge` `v0.2.3`）およびストアキャッシュ（`~/.forge/store`・Cargo 依存）を利用します。

## GitHub Release とセルフホストランナー

### リリース成果物の添付（`.github/workflows/release.yml`）

`v*` タグの push（または `workflow_dispatch`）で、署名済み `modile-<tag>.yadori`・生の `modile-<tag>.wasm`・`SHA256SUMS.txt` をビルドして GitHub Release に添付します。

| 種別 | 名前 | 用途 |
|---|---|---|
| Secret | `MODILE_SIGNING_KEY` | `yadori keygen` で作成した Ed25519 秘密鍵（タグリリース時は必須） |
| Variable | `MODILE_RELEASE_HOSTS` | 任意の既定許可ホスト（カンマ区切り）。未設定時は `manifest.json` の `permissions.network` を使用 |
| Variable | `MODILE_RUNNER` | `yadori-modile` を設定するとセルフホストランナーで実行（未設定・外部フォーク PR は `ubuntu-latest`） |

配布された `.wasm` から任意の Moodle ホスト向けに再パッケージする場合は、Rust を入れずに次のコマンドを実行できます。

```bash
./scripts/pack.sh \
  --wasm ./modile-v0.4.0.wasm \
  --host moodle.your-university.example \
  --key /path/to/your-signing.key \
  --out ./modile.yadori
```

`workflow_dispatch` で `tag` を空にするとリリースを作成せず、ドライランとして成果物のみアップロードします（`MODILE_SIGNING_KEY` 未設定かつ `allow_unsigned=true` なら未署名パックで検証）。

### セルフホストランナー（`.dev/ci/`・git 管理外）

ローカルマシン上で `bwrap` 隔離・使い捨て JIT ランナーと永続キャッシュ（`forge-store` / `forge-native-cache` / `cargo-registry` / `cargo-git` / `yadori-cli` / `target-w1`）を利用できます。

```bash
# 初回セットアップ（runner.tar.gz・Rust Forge v0.2.3・yadori CLI の事前ビルド）
.dev/ci/setup

# サンドボックス動作確認
.dev/ci/isolate test

# 1 ジョブ分の使い捨て JIT ランナーを起動
.dev/ci/start
```

公開リポジトリでは、外部フォークからの `pull_request` を常に `ubuntu-latest` に固定し、信頼できる実行のみセルフホストランナーにルーティングします。

## セキュリティ

- トークン・パスワードはプラグイン KV（非暗号化 BLOB）へ保存せず、エラー文・ログ・`list_sites` 応答にも含めません。
- `permissions.network` に登録された HTTPS ホスト以外への通信は Yadori の Egress Guard で遮断されます。
- `notifications` は未使用のため無効（`false`）とし、`notify` は import しません。

# 課題・未整理事項・調査事項

> 見つけた問題、まだ整理できていない事項、調べるべきことを置く場所。
> 実施すると決めたら Kanban（`kanban/`）にカードを作り、ここには 1 行のリンクだけ残す。
> 設計判断は各項目の詳細ファイル（`plan/<番号>.<名前>.md`）、計画は [ROADMAP.md](ROADMAP.md) へ。
> 解決したものは「解決済み」節へ移す（経緯が不要なら削除してよい）。

書式: `- **YYYY-MM-DD 見出し** — 事実 1〜2 行。関連: リンク / カード #N`

---

## 未解決

- **2026-12-24 ごく小さい migemo 辞書で `rustmigemo` が panic する** — 1〜2 語のテスト辞書で `kensak` まで
  入力すると `bit_vector.rs` で落ちる。実辞書 2 つでは、試した範囲で起きていない。
- **2026-12-24 ジャンプの収集は止まったドライブで worker を塞ぐ** — `execute_collect_jump_candidates` が
  同期の `std::fs::read_dir` を使い、8.12 T4 の時間切れが効かない。書庫一覧の読み込みにも時間切れは無い。
- **2026-12-24 起動時に応答しないドライブが 4 つ以上あると、他のタブの読み込みも最大 30 秒待つ** — worker 4 本を使い切るため。
- **2026-12-24 パターンリネームの入力欄** — 日本語入力でカーソル位置がずれる。`Ctrl+→` の横スクロールは内容の幅を超えて 500 桁まで進む。

- **2026-11-29 `Search.UseMigemo` が無視される** — 起動時は辞書が見つかれば常に migemo 有効
  （`AppState::new` が `use_migemo = true` を設定）。設定値 `false` は効かない。関連: [8.10 §8](8.10.migemo_library.md)
- **2026-11-29 C/Migemo は入力中の正規表現メタ文字を一部しかエスケープしない** — `c++` → `++`、
  `(a|b)` は括弧が崩れる。8.10 ではメタ文字を含むクエリを素通し（部分一致）で回避。
  C/Migemo 1.8.0 以降は `migemo_set_escape_chars` で全メタ文字をエスケープさせて解消（2026-12-01）。
  旧版 DLL（TWF 同梱など）では回避策のまま。1.8.0 DLL での実ロード検証は未実施。関連: [8.10 §5](8.10.migemo_library.md)

- **2026-09-18 Windows Terminal で `Ctrl+|` が届かない** — 7.25 の幅リセットキーが WT では
  rwf に届かない（診断バンドル `20260918-215728`）。関連: [7.25 §6](7.25.pane_width_resize.md) / カード #6

- **2026-09-20 タブが多いとタブバーに 2 個しか入らない** — ラベルのパス短縮長が 15 桁固定のため、
  1 タブ約 38 桁。96 桁端末に 7 タブだと 2 個＋`>` で残り 40 桁が空白のまま余る。
  タブ数に応じて短縮長を詰める案は未検討。関連: カード #32 / `rwf-bin/src/ui/tab_bar.rs`
- **2026-09-20 `● DIAG` バッジがタブバーの文字に重なる** — バッジはフレーム全体への
  オーバーレイ（`diag_badge.rs` の設計意図）なので、記録中は右端のタブ文字が隠れる。
  タブバー側で 14 桁を予約するかは未判断。関連: [7.15](7.15.diagnostic_report.md)
- **2026-09-26 herdr / alacritty で一覧・ダイアログが 1 桁ずれる（Windows 10 標準 ConPTY 由来）** — バンドル `20260926-115014`。
  曖昧幅説は否定（コンソール幅は全端末で `♪`=1 `…`=1、alacritty の単純出力も揃う）。
  再現: alacritty で起動時の Directory Unavailable ダイアログが `ネット ワーク名` と空白入りで出る。
  同じ rwf を WT で起動すると正常で、rwf のバッファ（スナップショット）にも空白はない。
  ratatui と同じ出力パターンを単体で流すと alacritty でも正常 → 端末に届く前の Windows 10 標準 ConPTY
  （alacritty・herdr が使う。WT は新しい自前 ConPTY）の再描画が原因と推定。
  検証 2026-09-26: alacritty の exe 横に NuGet `Microsoft.Windows.Console.ConPTY` 1.24.260710001 の
  `conpty.dll`+`OpenConsole.exe` を置いた複製で同時比較 → 標準 ConPTY は 6 回中 3 回空白、新 ConPTY は 4 回中 0 回。
  対処: alacritty はこの 2 ファイルを配置（rwf 側の変更不要）/ herdr は同機能なし（上流に要望）。関連: カード #36
- **2026-09-26 rwf-lib のテストが実 `%APPDATA%wfegistered_directory.json` を上書きする** —
  `test_register_folder_dialog_confirmation` などが `RegisterCurrentFolder` 経由で
  `RegisteredFolderManager::default_path()` に保存する。少なくとも 2026-09-09 から中身がテスト値
  （`/test/folder`）のまま。ユーザーの登録フォルダはそれ以前に消失している。

## 解決済み

- **2026-12-24 メニュー型カスタム関数が選択ダイアログから開けない** — 解決 2026-12-24（テストで再現）。
  `handle_dialog_input` が `Enter` を先に `Confirm` にして `OpenMenu` に届いていなかった。選択ダイアログの `Enter` は専用ハンドラに任せる。
  あわせて、メニュー項目の実行前にメニューと選択ダイアログを閉じるようにした。以前は、項目が開くダイアログ（削除確認など）が
  代わりに閉じられてメニューが残り、`$I` 付き関数や別メニューを指す項目は何も起きなかった。
  テスト: `rwf-bin` の `custom_function_selector_menu_tests`。関連: [8.12](8.12.dogfood_fixes.md)
- **2026-11-28 書庫の仮想フォルダの中からコピー（`c`）できなかった** — 解決 2026-11-28（ブランチ `feat/8.11-7zip-lib`）。
  `JobExecutor::copy_location` が書庫内のコピー元を `ArchiveHandler` の `extract_file` / `extract_all`（ディレクトリ）に回す。
  Redo も同じ経路。テスト: `rwf-bin` の `archive_virtual_folder_tests::copy_out_of_a_virtual_folder`。移動（`m`）は書庫を書き換えるので未対応のまま。
- **2026-09-19 `kanban-md init` が `.gitignore` に非アンカーの `kanban/` を追記する** —
  リポジトリ規約（ディレクトリパターンはアンカー必須）に反するため `/kanban/` に手で修正済み。
  ボードを作り直すときは再発に注意。

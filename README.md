# yobirin-llm

ローカルの翻訳モデル（llama.cpp の `llama-server`）を管理する、Windows のタスクトレイ常駐アプリです。
[pot](https://github.com/pot-app/pot-desktop) から OpenAI 互換 API として使うことを想定しています。

- 一定時間使わなければモデルを VRAM から下ろし、次の依頼で自動的に読み込み直します（読み込み中の依頼は待たせるだけで、エラーにしません）。
- マルチ GPU 環境では、使う GPU を選べます（選んだ GPU 以外には載せません）。
- モデルごとに依頼を補正します（PLaMo 3 Translate には `target_lang` と停止トークンを付け、pot の指示文を取り除くなど）。
- ストリーミング（SSE）をそのまま中継します。

> この README は作成中です（段階 5 の時点の下書き）。

## 必要なもの

| もの | 備考 |
|---|---|
| Windows 10 / 11 | |
| llama.cpp の `llama-server`（**新しいビルド**） | PLaMo 3 には b13083 以降で動作を確認（b8826 は非対応）。NVIDIA GPU なら CUDA 版を推奨 |
| NVIDIA ドライバ | CUDA 12.4 版の llama.cpp を使う場合 |
| 翻訳モデル（GGUF） | 例：PLaMo 3 Translate 2B Q4_K_M（約 1.8 GB） |

**置き場所について**：llama.cpp（CUDA 版は DLL が約 1.3 GB）とモデルは、**SSD に置くことを強く勧めます**。
USB 接続の HDD に置いたところ、OS のキャッシュから外れた後の最初の読み込みに 12〜15 秒かかりました（SSD かキャッシュに載っていれば約 2 秒）。

## インストール

1. llama.cpp の Windows 用 CUDA 版を [Releases](https://github.com/ggml-org/llama.cpp/releases) から取得し、同じフォルダに展開します。
   - `llama-<tag>-bin-win-cuda-12.4-x64.zip`（本体）
   - `cudart-llama-bin-win-cuda-12.4-x64.zip`（CUDA の DLL）
2. モデルを取得します。
   - PLaMo 3 Translate 2B：[pfnet/plamo-3-translate-2b-GGUF](https://huggingface.co/pfnet/plamo-3-translate-2b-GGUF) の `plamo-3-translate-2b-Q4_K_M.gguf`（2026-11-08 より前に取得したものは取り直してください）
   - Hy-MT2 1.8B を Ollama で使っていた場合は、Ollama のデータ（`%USERPROFILE%\.ollama\models\blobs\sha256-…`）がそのまま GGUF なので、コピーして使えます。
3. `yobirin-llm.exe` を起動します。初回起動時に `%APPDATA%\yobirin-llm\config.toml` が作られます。
   `llama_server_path` と、各モデルの `path` を自分の環境に合わせて直してください。

## pot の設定

pot の「設定 → サービス設定 → 翻訳」で **OpenAI** を追加し、次のように設定します。

| 項目 | 設定値 | 備考 |
|---|---|---|
| サービス | OpenAI | Azure ではない方 |
| リクエストパス | `http://127.0.0.1:8090/v1/chat/completions` | ポートは config.toml の `port` |
| API キー | 何でもよい（例：`local`） | 使いません |
| モデル | 何でもよい（例：`yobirin`） | 使いません。使うモデルは本アプリの設定で決めます |
| ストリーミング | オン・オフどちらでも可 | |
| プロンプト | 1 行目（system）：`$to`<br>2 行目（user）：`$text` | **推奨**。pot の初期プロンプトのままでも動きます |
| Request Arguments | そのままでよい | temperature などは本アプリがモデルごとに上書きします |

追加したら、翻訳サービスの一覧で使う順番に並べてください。

### 翻訳先の言語
翻訳先は本アプリの設定（`target`）で決めます。

| 設定 | 動き |
|---|---|
| `auto`（初期値） | 日本語の文章は英語へ、それ以外は日本語へ |
| `ja` / `en` | 常にその言語へ |
| `pot` | pot の翻訳ウィンドウで選んだ言語に従う（上の推奨プロンプトにしておく必要があります） |

## トレイのメニュー

起動するとタスクトレイにだけ常駐します（タスクバーにもコンソールにも何も出ません）。アイコンを右クリック（または左クリック）するとメニューが開きます。

| 項目 | 内容 |
|---|---|
| 状態の行 | `● 待機中 — PLaMo 3 Translate 2B / RTX 4070 Ti` のように、状態・モデル・GPU を表示（翻訳先が auto 以外なら `/ →en` も） |
| GPU ▸ | 使う GPU を選ぶ（推論中の依頼が終わってから切り替え、次の依頼で読み込み直す） |
| アンロードまで ▸ | 常駐／1 分／5 分／15 分／60 分（config.toml で好きな秒数にもできる） |
| 今すぐアンロード | VRAM からすぐに下ろす |
| 再試行 | 異常で止まっているときだけ表示 |
| Windows起動時に開始 | 自動起動のオン・オフ |
| ログを開く | ログのフォルダ（`%LOCALAPPDATA%\yobirin-llm\logs`）を開く |
| 設定… | 設定画面を開く（保存すると数秒で反映） |
| 終了 | llama-server を止めてから終了する |

アイコンの右下の点の色で状態が分かります：灰＝未ロード、黄＝ロード中、緑＝待機中、青＝推論中、赤＝異常。

### 設定画面

使うモデルとモデルファイル、コンテキスト長、翻訳先、GPU、アンロードまでの時間、llama-server.exe の場所、ポート、読み込みのタイムアウト、自動起動を変えられます。
モデルごとのプロファイル（依頼の補正の仕方）は、「config.toml を開く」から直接編集します。

| 変えた項目 | 反映のされ方 |
|---|---|
| 翻訳先、アンロードまでの時間、プロファイル | すぐに反映 |
| モデル、モデルファイル、GPU、コンテキスト長、llama-server.exe | 処理中の翻訳が終わってから止め、次の依頼で読み込み直す |
| ポート | プロキシだけを起動し直す（pot のリクエストパスも直してください） |

コマンドラインから終了させるには `yobirin-llm.exe --exit` を実行します。

## 仕組み

```
pot ─▶ yobirin-llm（127.0.0.1:8090）─▶ llama-server（127.0.0.1:空きポート、必要なときだけ起動）
```

詳しくは [SPEC.md](SPEC.md)（仕様）と [PLAN.md](PLAN.md)（実装の段階）を参照してください。

## 確認用の headless モード（開発者向け）

トレイを出さずに、ログを標準出力に出して動かせます。

```powershell
yobirin-llm.exe --headless --config <config.toml> --script "devices,serve"
```

手順は `devices`（GPU の一覧）、`r`（翻訳を 1 件）、`p:N`（N 件同時）、`u`（今すぐアンロード）、`w:N`（N 秒待つ）、`s`（状態）、`gpu:名前`、`serve` / `serve:N`（プロキシを起動）、`q`（終了）です。

## ライセンス

MIT（予定）。モデルにはそれぞれのライセンスがあります（PLaMo Community License、Tencent HY Community License など）。

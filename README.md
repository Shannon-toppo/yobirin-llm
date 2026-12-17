<p align="center"><img src="assets/icon-512.png" alt="" width="128"></p>

# yobirin-llm

ローカルの翻訳モデル（llama.cpp の `llama-server`）を管理する、Windows のタスクトレイ常駐アプリです。
[pot](https://github.com/pot-app/pot-desktop) から OpenAI 互換 API として使うことを想定しています。

- 使わない時間が続いたらモデルを VRAM から下ろし、次の依頼で自動的に読み込み直します。読み込み中の依頼はエラーにせず、待たせるだけです。
- マルチ GPU 環境では使う GPU を選べます。選んだ GPU 以外には載せません（nvidia-smi で確認できます）。
- モデルごとに依頼を補正します。PLaMo 3 Translate なら `target_lang` と停止トークンを付け、pot の指示文やシステムプロンプトを取り除きます。
- ストリーミング（SSE）をそのまま中継します。
- 起動するとタスクトレイにだけ常駐し、タスクバーにもコンソールにも何も出しません。常駐時のメモリは約 23 MB です。
- アプリが落ちても、llama-server は OS が一緒に終了させます（ジョブオブジェクトを使っています）。

```
pot ─▶ yobirin-llm（127.0.0.1:8090）─▶ llama-server（127.0.0.1:空きポート、必要なときだけ起動）
```

## 実測した速さ

RTX 4070 Ti で、pot と同じ形の依頼を、モデルを読み込み済みの状態で測りました。

| 文章 | Ollama + Hy-MT2 1.8B Q8 | yobirin-llm + PLaMo 3 Translate 2B Q4_K_M |
|---|---|---|
| 短文（日本語 → 英語） | 約 80 ms | 約 65 ms |
| 中くらい（英語 → 日本語、約 300 文字） | 約 655 ms | 約 275 ms |
| 中くらい（日本語 → 英語、約 120 文字） | 約 460 ms | 約 265 ms |

アンロード後の最初の依頼では、モデルの読み込みを待ちます。読み込みにかかる時間は、llama.cpp とモデルの置き場所と、OS のキャッシュに載っているかで変わります。llama-server の起動から準備ができるまでを測りました。

| llama.cpp とモデルの置き場所 | キャッシュに載っていない | キャッシュに載っている |
|---|---|---|
| NVMe の SSD | 約 2.0〜2.1 秒 | 約 1.8〜2.4 秒 |
| USB 接続の HDD | 約 14 秒 | 約 1.8 秒 |

キャッシュに載っていない状態は、キャッシュを通さずにコピーしたファイルを読ませて作りました。翻訳の時間は、この読み込み時間のあとに足されます。[置き場所](#置き場所)も参照してください。

## 必要なもの

| もの | 備考 |
|---|---|
| Windows 10 / 11（64 ビット） | |
| llama.cpp の `llama-server` の新しいビルド | PLaMo 3 は b13083 で動作を確認しました（b8826 は非対応）。NVIDIA GPU なら CUDA 版を推奨します |
| NVIDIA ドライバ | CUDA 12.4 版の llama.cpp を使う場合。ドライバが対応する CUDA のバージョンは `nvidia-smi` の右上で分かります |
| 翻訳モデル（GGUF） | 例：PLaMo 3 Translate 2B Q4_K_M（約 1.8 GB） |

### 置き場所
llama.cpp（CUDA 版は DLL だけで約 1.3 GB）とモデルは、**SSD に置くことを強く勧めます**。
アンロードした後の読み込みでは毎回これらのファイルを読みます。HDD に置くと、OS のキャッシュから外れた後の読み込みが遅くなります（上の表では、NVMe の SSD の約 2 秒に対して約 14 秒）。モデルだけを SSD に移し、llama.cpp を HDD に残すと、llama.cpp の DLL を読む分だけ遅くなります。

## インストール

1. llama.cpp を用意します。[Releases](https://github.com/ggml-org/llama.cpp/releases) から Windows 用の CUDA 版を取得し、同じフォルダに展開します。
   - `llama-<tag>-bin-win-cuda-12.4-x64.zip`（本体）
   - `cudart-llama-bin-win-cuda-12.4-x64.zip`（CUDA の DLL）
2. モデルを用意します。
   - PLaMo 3 Translate 2B：[pfnet/plamo-3-translate-2b-GGUF](https://huggingface.co/pfnet/plamo-3-translate-2b-GGUF) の `plamo-3-translate-2b-Q4_K_M.gguf`。2026-11-08 より前に取得したものは取り直してください。
   - Hy-MT2 1.8B を Ollama で使っていた場合：Ollama のデータ（`%USERPROFILE%\.ollama\models\blobs\sha256-…`）がそのまま GGUF なので、コピーして使えます。どのファイルかは `ollama show --modelfile <モデル名>` の `FROM` の行で分かります。
3. `yobirin-llm.exe` を起動します。初回は `%APPDATA%\yobirin-llm\config.toml` が作られ、トレイに通知が出ます。
4. トレイのアイコンを右クリックし、「設定…」を開きます。「llama-server.exe」と「モデルファイル」を、自分の環境に合わせて指定して「保存」します。
5. 必要なら、メニューの「Windows起動時に開始」にチェックを入れます。

## pot の設定

設定する前に、本アプリを起動しておいてください。pot は設定を保存するときに、実際に翻訳を依頼して接続を確かめます。本アプリが起動していないと、`Test Failed` と `TypeError: Failed to fetch` が出て保存できません。トレイにアイコンが出ていれば起動しています。

pot の「設定 → サービス設定 → 翻訳」で「OpenAI」を追加し、次のように設定します。

| 項目 | 設定値 | 備考 |
|---|---|---|
| サービス | OpenAI | Azure ではない方 |
| リクエストパス | `http://127.0.0.1:8090/v1/chat/completions` | ポートは設定画面の「ポート」 |
| API キー | 何でもよい（例：`local`） | 使いません |
| モデル | 何でもよい（例：`yobirin`） | 使いません。使うモデルは本アプリの設定で決めます |
| ストリーミング | オン（推奨） | 長文でも約 30 ms で訳文が出始めます。オフでも動きますが、全文ができるまで何も出ません（約 1,000 文字の英文で約 1 秒） |
| プロンプト | 1 行目（system）：`$to`<br>2 行目（user）：`$text` | 推奨。pot の初期プロンプトのままでも動きます |
| Request Arguments | そのままでよい | temperature などは本アプリがモデルごとに上書きします |

追加したら、翻訳サービスの一覧で使う順番に並べてください。

### 翻訳先の言語
翻訳先は本アプリの設定画面の「翻訳先」で決めます。

| 設定 | 動き |
|---|---|
| `auto`（初期値） | 日本語の文章は英語へ、それ以外は日本語へ訳します |
| `ja` / `en` | 常にその言語へ訳します |
| `potに従う` | pot の翻訳ウィンドウで選んだ言語に従います（上の推奨プロンプトにしておく必要があります） |

## トレイのメニュー

アイコンを右クリック（または左クリック）するとメニューが開きます。

| 項目 | 内容 |
|---|---|
| 状態の行 | 状態（`● 待機中` など）、モデル、GPU を 1 行ずつ表示します。翻訳先が auto 以外なら `翻訳先：en` のような行も出ます |
| GPU ▸ | 使う GPU を選びます（推論中の依頼が終わってから切り替え、次の依頼で読み込み直します） |
| アンロードまで ▸ | 常駐／1 分／5 分／15 分／60 分（設定画面で好きな時間にもできます） |
| 今すぐアンロード | VRAM からすぐに下ろします |
| 再試行 | 異常で止まっているときだけ表示されます |
| Windows起動時に開始 | 自動起動のオン・オフ |
| ログを開く | ログのフォルダ（`%LOCALAPPDATA%\yobirin-llm\logs`）を開きます |
| 設定… | 設定画面を開きます |
| 終了 | llama-server を止めてから終了します |

アイコンの右下の点の色で状態が分かります。灰は未ロード、黄はロード中、緑は待機中、紫はスリープ中、青は推論中、赤は異常です。

コマンドラインから終了させるには `yobirin-llm.exe --exit` を実行します。

## 設定画面

使うモデルとモデルファイル、コンテキスト長、翻訳先、GPU、アンロードまでの時間、スリープ待機、llama-server.exe の場所、ポート、読み込みのタイムアウト、テーマ、自動起動を変えられます。

テーマは「システム設定（既定）」「ダーク」「ライト」から選べ、設定画面とトレイのメニューの両方に効きます。「システム設定」では、Windows の「アプリ モード」（ライト／ダーク）に合わせます。

| 変えた項目 | 反映のされ方 |
|---|---|
| 翻訳先、アンロードまでの時間、プロファイル、テーマ | すぐに反映されます（テーマは、トレイのメニューには次に開いたときから） |
| モデル、モデルファイル、GPU、コンテキスト長、llama-server.exe | 処理中の翻訳が終わってから止め、次の依頼で読み込み直します |
| ポート | プロキシだけを起動し直します（pot のリクエストパスも直してください） |

設定画面は別のプロセスとして開くので、閉じれば設定画面が使っていたメモリはすべて解放されます。

## config.toml

設定は `%APPDATA%\yobirin-llm\config.toml` に保存されます。設定画面の「config.toml を開く」から直接編集でき、保存すると数秒で反映されます。
config.toml の書式が正しくない場合は、通知を出し、それまでの設定で動き続けます。

```toml
port = 8090                 # pot から受けるポート（127.0.0.1 だけで受けます）
active_model = "plamo-3-translate-2b"
target = "auto"             # pot | auto | ja | en
idle_timeout_sec = 300      # 最後の応答からアンロードまでの秒数。0 なら常駐
sleep_on_idle = false       # true にするとアイドル時にプロセスを残してモデル本体だけ VRAM から下ろし、高速復帰する
gpu = { name = "NVIDIA GeForce RTX 4070 Ti" }   # 省略すると最初の GPU
llama_server_path = 'C:\tools\llama-cuda\llama-server.exe'   # 空なら PATH から探す
load_timeout_sec = 120
log_bodies = false          # true にすると、翻訳する文章と結果もログに残します
theme = "system"            # system | dark | light（設定画面とトレイのメニューの見た目）

[[models]]
id = "plamo-3-translate-2b"
name = "PLaMo 3 Translate 2B"
engine = "llamacpp"
path = 'C:\models\plamo-3-translate-2b-Q4_K_M.gguf'
ctx_size = 4096
extra_args = ["--jinja", "--no-prefill-assistant"]   # llama-server に渡す追加の引数

[models.profile]            # 依頼の補正の仕方
system = ""                 # 空なら system メッセージを付けない
user_template = "{text}"    # 使える変数: {text} {target_code} {target_name}
native_auto = true          # auto をモデルに任せられるか（false なら文字の種類で ja / en を決める）
drop_params = ["top_p", "frequency_penalty", "presence_penalty"]   # 受けた依頼から消すキー
[models.profile.params]     # 上書きするパラメータ
temperature = 0
stop = ["<|plamo:tag|>", "<|plamo:bos|>"]
[models.profile.chat_template_kwargs]
target_lang = "{target_code}"
```

初期設定には PLaMo 3 Translate 2B と Hy-MT2 1.8B のプロファイルが入っています。
設定画面やトレイのメニューから保存すると、config.toml は書き直されます（手で書いたコメントは消えます）。

## トラブルシューティング

| 症状 | 確認すること |
|---|---|
| アイコンが赤く、「ポートを使えません」と出る | ほかのプログラムが 8090 番を使っています。設定画面でポートを変え、pot のリクエストパスも直してください |
| pot で `Test Failed` と `TypeError: Failed to fetch` が出る | 本アプリが起動しているか、トレイのアイコンで確かめてください。起動していれば、pot のリクエストパスのポートが設定画面の「ポート」と同じか確かめてください |
| 「モデルを読み込めません」と出る | 設定画面で、モデルファイルと llama-server.exe に「ファイルがあります」と表示されるか確認してください。`unknown tokenizer: 'plamo3'` は llama.cpp が古いときのエラーです（ログの `llama-server-YYYYMMDD.log` に出ます） |
| 「設定した GPU が見つかりません」と出る | GPU の構成が変わりました。メニューの「GPU」で選び直してください |
| 異常終了が続いて止まった | 60 秒以内に 3 回落ちると、自動の再起動を止めます。原因をログで確かめてから、メニューの「再試行」を押してください |
| アンロード後の最初の翻訳が遅い | llama.cpp とモデルを SSD に置いてください（[置き場所](#置き場所)） |
| pot でストリーミングが動かない | pot のバージョンが新しく、オリジンが変わった可能性があります。ログを確認してください（許可しているのは Tauri のオリジンだけです） |
| トレイのアイコンが消えていた | ログ（`app-YYYYMMDD.log`）の `ERROR` の行を見てください。異常終了したときは、その内容（panic の場所、例外のコード）を書きます。強制終了されたときはその場で書けないので、次に起動したときに「前回のトレイは正常に終了しませんでした」と書きます |

ログは `%LOCALAPPDATA%\yobirin-llm\logs` にあり、7 日より古いものは自動で消えます。翻訳する文章は、初期設定ではログに残しません。

## ソースからのビルド

Rust 1.93 以降と Windows SDK が必要です。Windows SDK の rc.exe で、exe にアイコン（`assets/app.ico`）を埋め込みます。

```powershell
cargo build --release
```

`target\release\yobirin-llm.exe` ができます（単体の exe で、約 9 MB）。

| crate | 役割 |
|---|---|
| `yobirin-core` | 設定、プロファイル、依頼の補正、各 trait の定義（OS にも非同期ランタイムにも依存しない） |
| `yobirin-engine-llamacpp` | 推論エンジンの llama.cpp 実装 |
| `yobirin-manager` | モデルの読み込み・アンロード・異常時の扱い |
| `yobirin-proxy` | OpenAI 互換のプロキシ |
| `yobirin-platform` | Windows 固有の処理（ジョブオブジェクトなど） |
| `yobirin-app` | トレイ、設定画面、配線 |

アプリは推論エンジンを `Engine` trait を通して使うので、vLLM などを足すときは crate を 1 つ追加し、`crates/yobirin-app/src/engines.rs` に 1 行足します。
詳しくは [SPEC.md](SPEC.md)（仕様）、[PLAN.md](PLAN.md)（実装の段階）、[docs/](docs/)（各段階の確認結果）を参照してください。

### 確認用の headless モード
トレイを出さずに、ログを標準出力に出して動かせます。

```powershell
yobirin-llm.exe --headless --config <config.toml> --script "devices,serve"
```

手順は `devices`（GPU の一覧）、`r`（翻訳を 1 件）、`p:N`（N 件同時）、`u`（今すぐアンロード）、`w:N`（N 秒待つ）、`s`（状態）、`gpu:名前`、`serve` / `serve:N`（プロキシを起動）、`q`（終了）です。

## ライセンス

MIT（[LICENSE](LICENSE)）。モデルにはそれぞれのライセンスがあります（PLaMo Community License、Tencent HY Community License など）。

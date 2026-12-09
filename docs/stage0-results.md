# 段階 0：実測結果（2026-12-09）

## 環境
- GPU：RTX 4070 Ti（12 GB、PCI 01:00.0）、RTX 3070（8 GB、PCI 02:00.0）、AMD 内蔵 GPU
- NVIDIA ドライバ 616.92（CUDA 13.4 まで対応）→ llama.cpp は **CUDA 12.4 版**を使う（13.5 版はドライバの対応範囲外）
- llama.cpp CUDA 版：b13083（`tools\llama-cuda\`）
- llama.cpp Vulkan 版：winget 版 b8826（PATH 上）

## PLaMo 3 への対応
| ビルド | 結果 |
|---|---|
| CUDA b13083 | 動作する。`target_lang` の `auto` / `ja` / `en` はすべて期待どおり |
| Vulkan b8826（winget） | **読み込めない**：`unknown tokenizer: 'plamo3'` |

→ PLaMo 3 を使うには新しいビルドが必要。Vulkan 版との速度比較は、新しい Vulkan 版を取得しない限りできない（今回は行っていない）。

## 翻訳の速さ（ウォーム状態、4070 Ti、非ストリーミング、3 回測定）

| 文章 | Ollama + Hy-MT2 Q8 | llama-server CUDA + Hy-MT2 Q8 | llama-server CUDA + PLaMo Q4_K_M |
|---|---|---|---|
| 短文 ja→en（約 20 文字） | 62 / 62 / 62 ms | 85 / 57 / 56 ms | 82 / 51 / 50 ms |
| 中くらい en→ja（約 300 文字） | 612 / 677 / 651 ms（115 トークン） | 671 / 731 / 710 ms（130 トークン） | **285 / 260 / 263 ms**（52 トークン） |
| 中くらい ja→en（約 120 文字） | 526 / 489 / 448 ms（80 トークン） | 459 / 451 / 457 ms（84 トークン） | **256 / 252 / 253 ms**（50 トークン） |

- 同じ Hy-MT2 同士なら、Ollama と llama-server はほぼ同じ速さ（Hy-MT2 は temperature 0.7 なので、出力トークン数が毎回違う）。
- PLaMo は出力トークン数が少なく、中くらいの文章で **約 2 倍速い**。完成の条件 1 を満たす見込み。

## コールドスタート（プロセスの起動から `/health` が 200 になるまで）
| 条件 | 時間 |
|---|---|
| PLaMo、ファイルが OS のキャッシュにある | 1.8〜1.9 秒（最初の短い依頼は +35 ms） |
| Hy-MT2、ファイルが OS のキャッシュにある | 1.4〜1.8 秒（+65 ms） |
| Hy-MT2、コピー直後に初めて読んだとき | 11.8 秒（ディスクからの読み込み） |
| 参考：Ollama + Hy-MT2（読み込み＋短い依頼） | 2.5 秒 |

→ キャッシュに載っていれば、アンロード後の最初の依頼は約 2 秒で返る。PC の起動直後など、キャッシュにないときは 10 秒前後かかることがある。

## GPU を選ぶ方法（3070 を選んだ場合）
| 方法 | nvidia-smi に llama-server が現れた GPU |
|---|---|
| `--device CUDA1` だけ | **4070 Ti と 3070 の両方**（4070 Ti 側にも約 170 MB の管理領域が作られる） |
| `CUDA_DEVICE_ORDER=PCI_BUS_ID` + `CUDA_VISIBLE_DEVICES=<3070 の UUID>` + `--device CUDA0` | **3070 だけ** |

→ SPEC 3.5 のとおり、環境変数を併用する方式で確定。nvidia-smi の `--query-compute-apps=pid,gpu_uuid` で PID ごとに確認できる（WDDM のため使用メモリは N/A）。

## Hy-MT2 のプロファイル
- Ollama のテンプレートは GGUF に入っているチャットテンプレートと同じ構造（`<｜hy_User｜>…<｜hy_Assistant｜>`）。llama-server の `--jinja` で同じように動き、翻訳結果も同等。
- パラメータは Ollama と同じ値を使う：temperature 0.7、top_k 20、top_p 0.6、repeat_penalty 1.05。
- 指示文は公式の形（`Translate the following segment into {target_name}, without additional explanation.\n\n{text}`）で問題なし。
- 停止トークンは GGUF の EOS で正しく止まった（追加の stop は不要）。

## RTX 3070 での計測（追加）

条件は 4070 Ti のときと同じ（ウォーム状態、非ストリーミング、3 回測定）。llama-server は `CUDA_VISIBLE_DEVICES=<3070 の UUID>` で 3070 に限定した。
Ollama は、ふだん使っているもの（11434 番ポート）には触れず、別に一時的な `ollama serve` を 11435 番ポートで立てて 3070 に限定した。ログに `using device CUDA0 (NVIDIA GeForce RTX 3070)` と出ることを確認している。

| 文章 | Ollama + Hy-MT2 Q8 | llama-server CUDA + Hy-MT2 Q8 | llama-server CUDA + PLaMo Q4_K_M |
|---|---|---|---|
| 短文 ja→en | 78 / 70 / 77 ms | 113 / 67 / 66 ms | 126 / 58 / 58 ms |
| 中くらい en→ja | 871 / 761 / 805 ms（123 トークン） | 801 / 761 / 844 ms（131 トークン） | **324 / 308 / 311 ms**（52 トークン） |
| 中くらい ja→en | 532 / 524 / 575 ms（88 トークン） | 533 / 495 / 545 ms（85 トークン） | **306 / 299 / 299 ms**（50 トークン） |

コールドスタート（3070、ファイルが OS のキャッシュにある状態）

| 条件 | 時間 |
|---|---|
| llama-server + PLaMo | 2.0〜2.5 秒（最初の短い依頼は +45 ms） |
| llama-server + Hy-MT2 | 1.5 秒（+70〜170 ms） |
| Ollama + Hy-MT2（読み込み＋短い依頼） | 1.7〜2.0 秒（CUDA を初めて使ったときだけ 28.6 秒） |

- 3070 は 4070 Ti に比べて、中くらいの文章で約 15〜20% 遅い。PLaMo なら 3070 でも約 0.3 秒で、4070 Ti で Ollama を使った場合（0.45〜0.68 秒）より速い。
- PLaMo のコールドスタートは Hy-MT2 よりも 0.5〜1 秒ほど長い。

### 計測中に気づいたこと（設計への反映）
1. **Ollama は `CUDA_VISIBLE_DEVICES` だけでは GPU を限定できなかった。** CUDA から隠した 4070 Ti を Vulkan 経由で見つけて、そちらを選んだ（`OLLAMA_VULKAN=0` と `GGML_VK_VISIBLE_DEVICES=-1` を足して、ようやく 3070 に限定できた）。
   → 本アプリでも、CUDA 版を使うときは Vulkan 側の GPU も隠す（`GGML_VK_VISIBLE_DEVICES=-1` を常に設定する）。llama.cpp の CUDA 版のビルドには Vulkan バックエンドが入っていないが、将来両方を含むビルドが出たときの保険として入れておく。
2. **一時的な `ollama serve` を終了しても、その子プロセス（Ollama 同梱の llama-server.exe）が 3 つ残り、VRAM を占有したままになった**（手で終了させた）。
   → SPEC 3.5 の「ジョブオブジェクト（KILL_ON_JOB_CLOSE）に入れる」が必要であることを裏づける実例。段階 2 の動作確認では、アプリを強制終了したときに子プロセスが残らないことを必ず確かめる。

## 未実施
- pot の実際の送信内容の記録 → 段階 3 で pot から実際に翻訳するときに行う。
- Vulkan 版（新しいビルド）との比較 → CUDA 版を標準にするので、必要なら後で行う。

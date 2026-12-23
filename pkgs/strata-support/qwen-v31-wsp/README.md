# Qwen v31 の直接重み編集の評価

2026-11-06 の候補は **不採用**。導入済みの UD-IQ4_XS-v31 は元の重みを維持しています。日本語・コード・ツール呼び出しへの特化は確認できていません。

[Weight-Space Programming の記事](https://rikiyat.github.io/blog/weight-space-programming/) を参考に、重みの検査、仮説に基づく直接編集、選定に使わない課題での比較を行いました。記事の Qwen3.5-0.8B の MLP 修復を再現するコードではありません。Qwen3.8-Flash-Next の BF16 router 行の小さな変更を試す独立した実験です。`experiment-20261106.json` に採否と限界、`comparison-20261106.json` に全課題の比較を記録しています。

`router_candidate.py` は元の pack を変更せず、別 inode の `dense.bin` と元行の控えを持つ候補ディレクトリを作ります。`accepted: false` を記録し、モデル設定への適用は行いません。元モデルの再測定、3分野の未使用課題、思考文の非悪化、通常設定での実生成を確認せず採用しないでください。今回の短い12問だけで広い能力向上は判断できません。

再現には、復元手順の Strata 0.2.11、HIP エンジン 0.1.57、v31 pack、Python 仮想環境（numpy を含む）が必要です。既定のソースは `~/src/Strata-0.2.11`、pack は `~/.local/share/strata/packs/unsloth-ud-iq4_xs-v31`。変更する場合は `STRATA_SOURCE` と `STRATA_PACK` を指定します。実行前に Strata/OpenCode が処理中でないことを確認し、サービスを停止してください。計測は GPU と最大44 GiBのホストRAMを使用します。

```bash
SRC=${STRATA_SOURCE:-$HOME/src/Strata-0.2.11}
PACK=${STRATA_PACK:-$HOME/.local/share/strata/packs/unsloth-ud-iq4_xs-v31}
PY=$SRC/.venv/bin/python
TOOLS=/etc/nixos/pkgs/strata-support/qwen-v31-wsp
CFG=$SRC/strata-unsloth-ud-iq4_xs-v31.json
OUT=$(mktemp -d "$HOME/.local/state/strata/qwen-v31-eval-XXXXXX")

"$PY" "$TOOLS/test_experiment.py" -v
"$PY" "$TOOLS/short_eval.py" prepare
systemctl --user stop strata.service
"$PY" "$TOOLS/short_eval.py" run "$CFG" "$OUT/base" --routing
"$PY" "$TOOLS/short_eval.py" run "$CFG" "$OUT/repeat"
"$PY" "$TOOLS/router_candidate.py" candidate "$PACK" \
  "$OUT/base/routing-counts.npz" "$OUT/candidate" --scale 1.01 --experts 4
"$PY" "$TOOLS/short_eval.py" run "$CFG" "$OUT/edited" --pack "$OUT/candidate"
"$PY" "$TOOLS/short_eval.py" compare "$OUT/base/results.json" \
  "$OUT/edited/results.json" --repeat "$OUT/repeat/results.json" > "$OUT/comparison.json"
systemctl --user start strata.service
```

評価用 context は8,192、通常設定は65,536です。引数・corpus・設定のハッシュ、採点 token ID と位置を照合し、不一致を拒否します。router trace はこの2枚構成では後段GPUの層10〜47だけです。層0〜9は候補で編集しません。trace 自体に位置IDはなく、serial window の実装と記録数を照合した対応付けです。

日本語・コード・ツールの各課題内の routing 回数を token 数で割り、課題平均、3分野の等重み平均から英語思考の頻度を引いて候補行を選びます。選定用の6問のみを使用します。行の拡大が常にその expert を優先するとは限りません。特殊 token と空白を除く内容 token の結果も別に示し、形式記号だけの改善を能力改善としません。

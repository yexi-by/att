# 示例

静态前缀已提供角色卡与术语表（如 `ミストリア` → `米斯特里亚`）。以下为单次请求的批次数据与提交结果示范。

批次数据（`read_batch`）：

```json
{
  "scope_key": "rpgm:data/Map001.json",
  "title": "Map001: 旅立ちの街道",
  "previous_context": [
    {
      "group_key": "ev01:p0:c00",
      "kind": "dialogue",
      "units": [
        {
          "role": "speaker",
          "source_text": "若い案内人",
          "translated_text": "年轻向导"
        },
        {
          "role": "body",
          "source_text": "北の山道は霧が濃いですよ。",
          "translated_text": "北边的山路雾气很重。"
        }
      ]
    }
  ],
  "target_groups": [
    {
      "group_key": "ev01:p0:c04",
      "kind": "dialogue",
      "units": [
        {
          "role": "speaker",
          "source_text": "カイル",
          "translated_text": "凯尔"
        },
        {
          "unit_id": 101,
          "role": "body",
          "source_text": "雨も、まだ止みそうにないな。\nそれでも夜明けまでには、\nミストリアの峠を越えておきたい。"
        },
        {
          "unit_id": 102,
          "role": "body",
          "source_text": "町に着いたらまず宿を確保しよう。\n⟪n1⟫の行方を探るのは、ひと息ついてからでも遅くないはずだ。"
        }
      ]
    },
    {
      "group_key": "ev01:p0:c08",
      "kind": "choice",
      "units": [
        {
          "unit_id": 103,
          "role": "choice",
          "source_text": "今のうちに峠へ向かう"
        },
        {
          "unit_id": 104,
          "role": "choice",
          "source_text": "霧が晴れるまで待つ"
        }
      ]
    }
  ]
}
```

提交结果（`submit_result`）：

```json
{
  "think": "- `ev01:p0:c04`：凯尔回应前文向导对山雾的提醒，首句 `雨も` 承接“雾重”译为“连这雨……”，次句补全同行团队主语“我们”，保持领队商议行程的沉稳口吻。",
  "items": [
    {
      "unit_id": 101,
      "translation": "连这雨看样子一时半会儿也停不了啊。\n不过我们还是尽量赶在天亮前翻过米斯特里亚山口吧。"
    },
    {
      "unit_id": 102,
      "translation": "到了镇上先找家旅店落脚吧。\n打听⟪n1⟫下落的事，等歇口气再说也不迟。"
    },
    {
      "unit_id": 103,
      "translation": "趁现在赶往山口"
    },
    {
      "unit_id": 104,
      "translation": "等雾散了再动身"
    }
  ]
}
```

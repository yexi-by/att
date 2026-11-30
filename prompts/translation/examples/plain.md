# 示例

静态前缀已提供角色卡与术语表（例如 `ミストリア` → `米斯特里亚`）。以下为单次 TaskBlock 请求的 User Message 与结构化 JSON 输出示范。

输入：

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
          "source_text": "若い案内人",
          "translated_text": "年轻向导"
        },
        {
          "unit_id": 101,
          "role": "body",
          "source_text": "雨は、まだ止みそうにない。\nそれでも夜明けまでには、\nミストリアの峠を越えておきたいんだ。"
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
          "source_text": "急いで峠を越える"
        },
        {
          "unit_id": 104,
          "role": "choice",
          "source_text": "村へ引き返す"
        }
      ]
    }
  ]
}
```

输出：

```json
{
  "think": "- `ev01:p0:c04`: 承接前文年轻向导提醒山路起雾的语境，保持干练稳重口吻；`ミストリア` 按术语译为「米斯特里亚」。\n- `unit_id 101` 原含两处硬换行与 3 行节奏，译文在保留节奏的前提下精简为两行自然对白。\n- `unit_id 102` 原样保留人物引用短占位符 `⟪n1⟫`。",
  "items": [
    {
      "unit_id": 101,
      "translation": "这雨看样子一时半会儿还停不了。\n不过我还是想赶在天亮前翻过米斯特里亚山口。"
    },
    {
      "unit_id": 102,
      "translation": "到了镇上先找家旅店落脚吧。\n打听⟪n1⟫下落的事，等歇口气再说也不迟。"
    },
    {
      "unit_id": 103,
      "translation": "趁早翻过山口"
    },
    {
      "unit_id": 104,
      "translation": "折返村里"
    }
  ]
}
```

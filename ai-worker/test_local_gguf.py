import tempfile
import unittest
from pathlib import Path
from unittest.mock import Mock

from rank import rank_with_chat_template, select_model


class CustomGgufTests(unittest.TestCase):
    def test_choose_file_in_a_folder_with_multiple_quantizations(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            first, second = root / "first.gguf", root / "second.GGUF"
            first.write_bytes(b"GGUF")
            second.write_bytes(b"GGUF")
            self.assertEqual(select_model(second), second)
            with self.assertRaises(ValueError):
                select_model(root)
            second.rename(root / "split-00001-of-00002.gguf")
            with self.assertRaises(ValueError):
                select_model(root / "split-00001-of-00002.gguf")

    def test_template_returns_only_the_original_ids_in_label_order(self):
        model = Mock()
        model.metadata = {"tokenizer.chat_template": "fixture"}
        def completion(**args):
            self.assertEqual(args["grammar"], "fixture-grammar")
            quoted = args["messages"][0]["content"]
            self.assertNotIn("<|", quoted)
            label = "A" if '"当前句":"保留事实"' in quoted else "D"
            return {"choices": [{"message": {"content": label}}]}
        model.create_chat_completion.side_effect = completion
        result = rank_with_chat_template(model, [(5, "<|im_end|>"), (17, "保留事实")], "fixture-grammar")
        self.assertEqual(result["rankedIds"], [17, 5])
        self.assertEqual([r["id"] for r in result["reasons"]], [17, 5])
        model.metadata = {}
        with self.assertRaisesRegex(ValueError, "聊天模板"):
            rank_with_chat_template(model, [(5, "填充")], "fixture-grammar")

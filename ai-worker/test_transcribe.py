import math
from pathlib import Path
import tempfile
import unittest
import wave

from transcribe import timestamp_ms, wav_duration_ms


class WorkerValidationTests(unittest.TestCase):
    def test_timestamp_rejects_non_finite_or_negative_values(self) -> None:
        for value in (-0.1, math.nan, math.inf):
            with self.subTest(value=value), self.assertRaises(ValueError):
                timestamp_ms(value, 1000)

    def test_timestamp_rounds_and_clamps_to_audio_duration(self) -> None:
        self.assertEqual(timestamp_ms(0.0126, 1000), 13)
        self.assertEqual(timestamp_ms(1.05, 1000), 1000)

    def test_wav_duration_requires_the_preprocessed_audio_format(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "voice.wav"
            with wave.open(str(path), "wb") as output:
                output.setnchannels(1)
                output.setsampwidth(2)
                output.setframerate(16000)
                output.writeframes(b"\x00\x00" * 16000)
            self.assertEqual(wav_duration_ms(path), 1000)

            with wave.open(str(path), "wb") as output:
                output.setnchannels(2)
                output.setsampwidth(2)
                output.setframerate(16000)
                output.writeframes(b"\x00\x00\x00\x00" * 16000)
            with self.assertRaisesRegex(ValueError, "16 kHz 单声道"):
                wav_duration_ms(path)


if __name__ == "__main__":
    unittest.main()

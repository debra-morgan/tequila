#!/usr/bin/env python3
"""progress-window.py FOLDER: tequila's window for the time it builds pipelines, on Linux.

Tequila writes state.json there (TEQUILA_NATIVE_EMBED_DIR; panels/waiting.rs, write_embed) and reads action.txt: "play" or "quit".
The window is there while state.json is, and ends with the process given by --pid, if any.
"""
import argparse
import json
import os
import pathlib

from PyQt6.QtCore import Qt, QTimer
from PyQt6.QtWidgets import QApplication, QHBoxLayout, QLabel, QProgressBar, QPushButton, QVBoxLayout, QWidget

STYLE = """
QWidget { background: #17181c; color: #e9e9ec; font-size: 14px; }
QLabel#title { font-size: 21px; font-weight: 600; }
QLabel#quiet { color: #a3a5ad; }
QProgressBar { background: #2a2c33; border: none; border-radius: 5px; min-height: 10px; max-height: 10px; }
QProgressBar::chunk { background: #e0a23c; border-radius: 5px; }
QPushButton { background: #2f323a; border: none; border-radius: 6px; padding: 8px 18px; }
QPushButton:hover { background: #3b3f49; }
QPushButton:disabled { color: #6d7078; }
"""


class Progress(QWidget):
    def __init__(self, folder: pathlib.Path, pid: int | None):
        super().__init__()
        self.folder, self.pid, self.over = folder, pid, False
        self.setWindowTitle("Tequila")
        self.setStyleSheet(STYLE)
        self.setFixedWidth(560)
        self.title, self.about, self.step, self.count, self.then = (QLabel() for _ in range(5))
        self.title.setObjectName("title")
        for quiet in (self.about, self.count, self.then):
            quiet.setObjectName("quiet")
        for text in (self.title, self.about, self.step, self.then):
            text.setWordWrap(True)
            text.setTextFormat(Qt.TextFormat.PlainText)
        self.bar = QProgressBar(textVisible=False)
        self.play = QPushButton("Play now", clicked=lambda: self.ask("play"))
        row = QHBoxLayout()
        row.addWidget(self.count)
        row.addStretch()
        row.addWidget(self.play)
        lines = QVBoxLayout(self)
        lines.setContentsMargins(28, 24, 28, 22)
        lines.setSpacing(12)
        for part in (self.title, self.about, self.step, self.bar):
            lines.addWidget(part)
        lines.addLayout(row)
        lines.addWidget(self.then)
        self.timer = QTimer(self, interval=200, timeout=self.look)
        self.timer.start()

    def ask(self, what: str):
        part = self.folder / "action.tmp"
        part.write_text(what)
        part.replace(self.folder / "action.txt")

    def look(self):
        if self.pid is not None and not pathlib.Path(f"/proc/{self.pid}").exists():
            return self.end()
        try:
            state = json.loads((self.folder / "state.json").read_text())
        except FileNotFoundError:
            # Tequila takes it away when the game's window comes; before the first one there is nothing to show yet.
            return self.end() if self.isVisible() else None
        except (OSError, ValueError):
            return None
        self.title.setText(state.get("title", ""))
        self.about.setText(state.get("about", ""))
        self.step.setText(state.get("doingLine") or state.get("stepLine", ""))
        self.count.setText(state.get("countLine", ""))
        self.play.setText(state.get("playLabel") or "Play now")
        self.then.setText(state.get("playAbout", ""))
        self.then.setVisible(bool(self.then.text()))
        self.bar.setValue(int(state.get("percent", 0)))
        self.play.setEnabled(bool(state.get("canPlayNow")))
        if not self.isVisible():
            self.show()

    def end(self):
        self.over = True
        self.timer.stop()
        QApplication.quit()

    def closeEvent(self, event):
        if not self.over:
            self.ask("quit")
            self.end()
        event.accept()


def main():
    given = argparse.ArgumentParser(description=__doc__)
    given.add_argument("folder", type=pathlib.Path)
    given.add_argument("--pid", type=int)
    given.add_argument("--picture", type=pathlib.Path, help="save what the window shows after a second, and end")
    asked = given.parse_args()
    app = QApplication([])
    app.setQuitOnLastWindowClosed(False)
    app.setDesktopFileName("tequila")
    window = Progress(asked.folder, asked.pid)
    if asked.picture:
        QTimer.singleShot(1000, lambda: (window.grab().save(os.fspath(asked.picture)), window.end()))
    app.exec()


if __name__ == "__main__":
    main()

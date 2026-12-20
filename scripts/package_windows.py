"""Package the release executable with a static Windows FFmpeg distribution."""
import shutil
import sys
from pathlib import Path
from zipfile import ZIP_DEFLATED, ZipFile

app, ffmpeg = map(Path, sys.argv[1:])
files = {
    app.name: app,
    "ffmpeg.exe": ffmpeg / "bin/ffmpeg.exe",
    "ffprobe.exe": ffmpeg / "bin/ffprobe.exe",
    "FFmpeg-LICENSE.txt": ffmpeg / "LICENSE",
    "FFmpeg-README.txt": ffmpeg / "README.txt",
}
for path in files.values():
    if not path.is_file():
        sys.exit(f"파일을 찾을 수 없습니다. {path}")

out = Path("dist/Simple-Encoder-Windows-x64.zip")
out.parent.mkdir(exist_ok=True)
temp = out.with_suffix(".zip.tmp")
with ZipFile(temp, "w", compression=ZIP_DEFLATED, compresslevel=4) as package:
    for name, path in files.items():
        print(f"{name} ({path.stat().st_size:,} bytes)")
        with path.open("rb") as source, package.open(f"Simple Encoder/{name}", "w") as dest:
            shutil.copyfileobj(source, dest, length=1024 * 1024)
with ZipFile(temp) as package:
    bad = package.testzip()
    if bad:
        sys.exit(f"압축 파일 검사 실패. {bad}")
temp.replace(out)
print(f"{out} ({out.stat().st_size:,} bytes)")

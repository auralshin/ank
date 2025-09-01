import os

# Directories to include
INCLUDE_DIRS = [
    "core",
    "apps",
    "protocols",
    "strategy"
]

# File extensions to include
INCLUDE_EXTS = {".json", ".rs", ".yaml"}

# Output file
OUTPUT_FILE = "all_code.txt"

def should_include_file(path):
    _, ext = os.path.splitext(path)
    return ext in INCLUDE_EXTS

with open(OUTPUT_FILE, "w", encoding="utf-8") as out:
    for base_dir in INCLUDE_DIRS:
        for root, _, files in os.walk(base_dir):
            for file in sorted(files):
                file_path = os.path.join(root, file)
                if should_include_file(file_path):
                    rel_path = os.path.relpath(file_path, ".")
                    out.write(f"\n\n===== FILE: {rel_path} =====\n\n")
                    try:
                        with open(file_path, "r", encoding="utf-8") as f:
                            out.write(f.read())
                    except Exception as e:
                        out.write(f"<< ERROR READING FILE: {e} >>\n")

print(f"Combined code written to {OUTPUT_FILE}")

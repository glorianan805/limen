"""Optional, explicit local progress file for matching owned display captures."""
import json
import os
from pathlib import Path
import time


def progress(stage, **fields):
    filename = os.environ.get('LIMEN_MEDIA_PROGRESS_FILE')
    if not filename:
        return
    path = Path(filename)
    data = dict(consumer=os.environ.get('LIMEN_MEDIA_CONSUMER'), stage=stage,
                unix_time_ns=time.time_ns(), **fields)
    temporary = path.with_name(path.name + '.new')
    temporary.write_text(json.dumps(data) + '\n')
    temporary.replace(path)

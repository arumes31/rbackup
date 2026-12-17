"""Encode the README tour from existing synthetic fixture screenshots.

Run from the repository root: python .github/assets/build-screenshot-tour.py
Requires Python 3, Pillow, and the regular and bold DejaVu Sans TTFs. The
Debian/Ubuntu font directory is the default; set RBACKUP_TOUR_FONT_DIR to the
folder containing both fonts if they are installed elsewhere. No service is started.
"""
from os import environ
from pathlib import Path
ROOT = Path(__file__).resolve().parents[2]
P=ROOT.parent
def slideshow(n,name,shots,title,palette):
 from PIL import Image,ImageDraw,ImageFont
 d=P/n/'.github/assets';d.mkdir(parents=True,exist_ok=True)
 font_dir=Path(environ.get('RBACKUP_TOUR_FONT_DIR','/usr/share/fonts/truetype/dejavu'))
 font=font_dir/'DejaVuSans.ttf';bold=font_dir/'DejaVuSans-Bold.ttf'
 frames=[]
 for i,(path,caption) in enumerate(shots,1):
  with Image.open(P/n/path) as source:
   orig=source.convert('RGB')
  orig.thumbnail((1160,625))
  frame=Image.new('RGB',(1200,768),palette[0]); frame.paste(orig,((1200-orig.width)//2,65+(626-orig.height)//2))
  p=ImageDraw.Draw(frame); p.text((25,15),title,font=ImageFont.truetype(bold,28),fill=palette[1])
  p.text((25,715),f'{i} / {len(shots)}  ·  {caption}',font=ImageFont.truetype(font,24),fill=palette[1])
  frames.append(frame)
 frame=frames[0]
 frame.save(d/f'{name}-still.webp',quality=84,method=6)
 for q in (73,63,52,40):
  fp=d/f'{name}.webp';frame.save(fp,save_all=True,append_images=frames[1:],duration=3600,loop=0,quality=q,method=6)
  if fp.stat().st_size<1000000:break
 assert fp.stat().st_size<1000000

slideshow(ROOT.name, "demo-tour", [('assets/screenshots/home-backup-jobs.png', 'Review a host backup job'), ('assets/screenshots/restore-points.png', 'Choose a recorded restore point'), ('assets/screenshots/restore-wizard.png', 'Review the file restore wizard'), ('assets/screenshots/health.png', 'Check verification and maintenance')], 'rbackup  /  demo screenshots', ('#10251f', '#e3fff1'))

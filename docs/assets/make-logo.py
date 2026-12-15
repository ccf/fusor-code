#!/usr/bin/env python3
"""Draws the Fusor logo: the block-letter wordmark as vector shapes, so no font is needed.

The word runs through a cool gradient; the U is the vessel, drawn hot, holding the core.

    python3 docs/assets/make-logo.py docs/assets/fusor-logo-dark.svg dark
    python3 docs/assets/make-logo.py docs/assets/fusor-logo-light.svg light
"""
import sys
LIGHT = len(sys.argv) > 2 and sys.argv[2] == 'light'
C0, C1, RAY = ('#fff7d6', '#ffb347', '#e8590c') if LIGHT else ('#ffffff', '#fff3b0', '#fff3b0')
L={
'F':["███████╗","██╔════╝","█████╗  ","██╔══╝  ","██║     ","╚═╝     "],
'U':["██╗   ██╗","██║   ██║","██║   ██║","██║   ██║","╚██████╔╝"," ╚═════╝ "],
'S':["███████╗","██╔════╝","███████╗","╚════██║","███████║","╚══════╝"],
'O':[" ██████╗ ","██╔═══██╗","██║   ██║","██║   ██║","╚██████╔╝"," ╚═════╝ "],
'R':["██████╗ ","██╔══██╗","██████╔╝","██╔══██╗","██║  ██║","╚═╝  ╚═╝"],
}
W,H=14,26          # one character cell
PAD=28
rows=[''.join(L[c][i] for c in 'FUSOR') for i in range(6)]
cols=len(rows[0])
u0=len(L['F'][0]); u1=u0+len(L['U'][0])       # the U's columns
x1,x2,y1,y2=0.32*W,0.68*W,0.38*H,0.62*H
def seg(ch,x,y):
    p={ '═':[f"M{x},{y+y1}H{x+W}",f"M{x},{y+y2}H{x+W}"],
        '║':[f"M{x+x1},{y}V{y+H}",f"M{x+x2},{y}V{y+H}"],
        '╗':[f"M{x},{y+y1}H{x+x2}V{y+H}",f"M{x},{y+y2}H{x+x1}V{y+H}"],
        '╔':[f"M{x+W},{y+y1}H{x+x1}V{y+H}",f"M{x+W},{y+y2}H{x+x2}V{y+H}"],
        '╝':[f"M{x},{y+y2}H{x+x2}V{y}",f"M{x},{y+y1}H{x+x1}V{y}"],
        '╚':[f"M{x+W},{y+y2}H{x+x1}V{y}",f"M{x+W},{y+y1}H{x+x2}V{y}"]}
    return p[ch]
blocks={'w':[], 'u':[]}; lines={'w':[], 'u':[]}
for r,row in enumerate(rows):
    for c,ch in enumerate(row):
        if ch==' ': continue
        k='u' if u0<=c<u1 else 'w'
        x,y=PAD+c*W,PAD+r*H
        if ch=='█': blocks[k].append(f"M{x},{y}h{W+0.4}v{H+0.4}h-{W+0.4}z")
        else: lines[k]+=seg(ch,x,y)
tw,th=cols*W+2*PAD,6*H+2*PAD
cx=PAD+(u0+4.0)*W; cy=PAD+1.9*H          # the core, held inside the U
svg=f'''<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {tw} {th}" width="{tw}" height="{th}" role="img" aria-label="Fusor">
  <title>Fusor</title>
  <defs>
    <linearGradient id="word" gradientUnits="userSpaceOnUse" x1="{PAD}" y1="0" x2="{tw-PAD}" y2="0">
      <stop offset="0" stop-color="#3b9dff"/>
      <stop offset="0.3" stop-color="#6d5efc"/>
      <stop offset="0.65" stop-color="#b44df5"/>
      <stop offset="1" stop-color="#f0468f"/>
    </linearGradient>
    <linearGradient id="vessel" gradientUnits="userSpaceOnUse" x1="0" y1="{PAD}" x2="0" y2="{th-PAD}">
      <stop offset="0" stop-color="#ffd166"/>
      <stop offset="0.55" stop-color="#ff9a3c"/>
      <stop offset="1" stop-color="#ff5d5d"/>
    </linearGradient>
    <radialGradient id="core">
      <stop offset="0" stop-color="{C0}"/>
      <stop offset="0.28" stop-color="{C1}"/>
      <stop offset="0.6" stop-color="#ff8a3c" stop-opacity="0.8"/>
      <stop offset="1" stop-color="#ff7a45" stop-opacity="0"/>
    </radialGradient>
    <filter id="glow" x="-40%" y="-40%" width="180%" height="180%">
      <feGaussianBlur stdDeviation="5" result="b"/>
      <feMerge><feMergeNode in="b"/><feMergeNode in="SourceGraphic"/></feMerge>
    </filter>
  </defs>
  <g fill="none" stroke="url(#word)" stroke-width="1.6" opacity="0.7"><path d="{''.join(lines['w'])}"/></g>
  <path fill="url(#word)" d="{''.join(blocks['w'])}"/>
  <g filter="url(#glow)">
    <g fill="none" stroke="url(#vessel)" stroke-width="1.6" opacity="0.85"><path d="{''.join(lines['u'])}"/></g>
    <path fill="url(#vessel)" d="{''.join(blocks['u'])}"/>
  </g>
  <circle cx="{cx}" cy="{cy}" r="{1.55*W}" fill="url(#core)"/>
  <g stroke="{RAY}" stroke-width="1.2" stroke-linecap="round" opacity="0.85">
    <path d="M{cx-1.25*W},{cy}H{cx-0.75*W}M{cx+0.75*W},{cy}H{cx+1.25*W}M{cx},{cy-1.25*W}V{cy-0.75*W}M{cx},{cy+0.75*W}V{cy+1.25*W}"/>
  </g>
</svg>
'''
open(sys.argv[1],'w').write(svg)

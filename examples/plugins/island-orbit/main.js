// The host keeps activity actions, alerts and the expanded pages.
let last;
function render(state) {
  last = state;
  const {rev, width:w, height:h, expanded, focus, activities} = state;
  const current = activities.find(a => a.id === focus);
  const frame = {
    rev, bg: desk.settings.color || '#142039', radius: expanded ? 22 : 12,
    draw: ['circle 4 4 38 #668AFF26', 'circle '+(w-8)+' '+h+' 54 #49E3CE20']
  };
  // An empty compact drawing delegates to the host (including other plugins' art).
  if (!expanded && current && current.text && !current.canvas && w > 95) {
    const color = current.level === 'urgent' ? '#FFBD73' : '#75EAD3';
    const label = current.text.replace(/[;\r\n]/g,' ');
    frame.compact = [
      'ring 17 '+(h/2)+' 7 2 1 #FFFFFF33',
      'ring 17 '+(h/2)+' 7 2 '+((current.value ?? 100)/100)+' '+color,
      'text 32 0 '+(w-42)+' '+h+' 12 l #FFFFFF '+label
    ];
  }
  if (expanded && activities.length) {
    frame.header = [];
    frame.buttons = [];
    const count = Math.min(4,activities.length);
    const cell = (w-32)/count;
    for (let n=0;n<count;n++) {
      const a=activities[n], x=16+cell*n;
      const label=(a.text||a.id).replace(/[;\r\n]/g,' ');
      frame.header.push('rect '+x+' 2 '+(cell-4)+' 28 10 '+(a.id===focus?'#387E86':'#FFFFFF19'));
      frame.header.push('text '+(x+4)+' 2 '+(cell-12)+' 28 11 c #FFFFFF '+label);
      frame.buttons.push({x,y:2,w:cell-4,h:28,act:'focus.'+n});
    }
  }
  desk.islandHost.render(frame);
}
desk.islandHost.onChange(render);
desk.on('set', () => { if (last) render(last); });
desk.on('act',({act})=>{
  if(!act.startsWith('focus.')) return;
  const entry=last?.activities[Number(act.slice(6))];
  if(entry) desk.islandHost.focus(entry.id);
});

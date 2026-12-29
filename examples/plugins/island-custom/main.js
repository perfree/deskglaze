// Draw a home page. Leave publisher canvases and activity actions to DeskGlaze.
let last;
function render(state) {
  last = state;
  const {rev, width:w, height:h, expanded, focus, activities} = state;
  const current = activities.find(a => a.id === focus);
  const frame = {
    rev, bg: desk.settings.color || '#142039', radius: expanded ? 22 : 12,
    draw: ['circle 4 4 38 #668AFF26', 'circle '+(w-8)+' '+h+' 54 #49E3CE20']
  };
  const surface = state.surface;
  // Turn on Always visible and open Home to see the badge grow. No media permission needed.
  const badge = surface?.motion === 1 && surface.page === 'home' && !surface.alert &&
    (expanded || (!surface.sensor && surface.parts?.length === 1 && !surface.parts[0].canvas));
  if (surface?.motion === 1) {
    frame.transition = {
      open: {ms:280, curve:'spring'}, close: {ms:210, curve:'out'},
      resize: {ms:180, curve:'smooth'}, split:0.4, lift:6
    };
  }
  if (surface?.chrome === 1) {
    // The same menu works on a tab, a compact slot and a dot.
    frame.context = [
      {bind:'publisher', when:'publisher'},
      {bind:'pages', text:desk.lang === 'en' ? 'All activities' : '全部活动'},
      {bind:'provider', when:'system'}
    ];
    if (expanded) {
      // Page indices belong to this snapshot. Never save them in settings.
      frame.nav = ['icon 20 12 16 E712 #75EAD3'];
      frame.navHits = [{x:12,y:4,w:32,h:32,bind:'pages'}];
      const page = surface.pages.find(p => p.selected);
      const label = (page?.name || surface.page).replace(/[;\r\n]/g,' ');
      frame.nav.push('text 52 0 220 40 13 l #FFFFFF '+label);
    } else {
      frame.parts = surface.parts.map(slot => {
        if (slot.canvas) return {};
        const value = slot.left != null ? slot.left+'s' : slot.text || surface.idle.join(' ');
        const label = value.replace(/[;\r\n]/g,' ');
        const left = badge ? 32 : 6;
        return {draw:['text '+left+' 0 '+Math.max(1,slot.w-left-6)+' '+slot.h+' 12 c #FFFFFF '+label]};
      });
      frame.dots = surface.dots.map(() => ({draw:['ring 12 12 7 2 1 #75EAD3']}));
    }
  }
  // An empty compact drawing delegates to the host (including other plugins' art).
  if (!expanded && !frame.parts && current && current.text && !current.canvas && w > 95) {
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
  if (badge) {
    // Root coordinates include navigation and the optional header. Body hits stay body-local.
    const top = surface.top + (frame.header?.length ? surface.header : 0);
    const rect = expanded ? {x:16,y:top+8,w:32,h:32} : {x:6,y:(h-20)/2,w:20,h:20};
    frame.layers = [{...rect, id:'clock', follow:true, unit:24, draw:[
      'circle 12 12 11 #28555E', 'icon 5 5 14 E916 #75EAD3'
    ]}];
  }
  // The optional surface is absent on earlier API 10 hosts.
  if (expanded && state.surface?.page === 'home' && state.surface.data) {
    const label = desk.lang === 'en' ? 'Start 5 min' : '计时 5 分钟';
    frame.bodyHeight = 56;
    frame.body = [
      'text '+(badge ? 56 : 20)+' 4 92 40 22 l #FFFFFF '+state.surface.data.clock,
      'rect 150 8 128 32 12 #28555E',
      'text 150 8 128 32 13 c #FFFFFF '+label
    ];
    frame.controls = [{x:150,y:8,w:128,h:32,bind:'timer.300'}];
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

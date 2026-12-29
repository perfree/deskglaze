let values;
async function refresh() {
  values = await desk.system.stats();
  const cpu = values.cpu ?? 0, mem = values.mem ?? 0;
  desk.bar('load',{text:'CPU '+cpu+'%'});
  desk.dock.item('memory',{text:mem+'%',sub:'RAM',value:mem,act:'refresh'});
  desk.control({text:'CPU '+cpu+'%',icon:'E9D9',act:'refresh'});
  desk.island('status',{text:'RAM '+mem+'%',level:'active',value:mem,icon:'E9D9'});
  desk.panel({type:'column',gap:6,children:[
    {type:'title',text:'DeskGlaze'},
    {type:'grid',cols:2,children:[{type:'big',text:'CPU '+cpu+'%'},{type:'big',text:'RAM '+mem+'%'}]},
    {type:'bar',value:mem,text:'RAM'},
    {type:'button',text:'↻',act:'refresh'}
  ]});
  desk.events.emit('workbench.updated',values);
}
desk.plugins.expose('stats',['workbench-client'],()=>values);
desk.commands.register('refresh',{title:desk.lang==='zh'?'刷新状态':'Refresh status'},refresh);
desk.on('show',refresh);
await refresh();
setInterval(refresh,5000);

function draw(data) { desk.bar({text: (data?.mem_total ?? '…')+' GB'}); }
desk.events.on('workbench.updated',(data,from)=>{ if (from==='workbench') draw(data); });
desk.plugins.call('workbench','stats').then(draw,()=>draw(null));

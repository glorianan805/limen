/* Public aggregate refresh. No cookies, identities, trackers or remote scripts. */
const api='https://limen-telemetry.jilrot.workers.dev';
const root=document.querySelector('[data-compat]');
if(root){
 const game=root.dataset.game,preview=root.dataset.preview==='true';
 const text=(tag,value,parent)=>{const n=document.createElement(tag);n.textContent=String(value??'Unavailable');parent.append(n);return n;};
 const labels={sources:'Daily senders',worked:'Worked',runs_share:'Games that run',frame_rate_band:'Typical frame rate',tier:'Mac',hours_played:'Hours played',share:'Share of sessions'};
 function settings(value){
  if(!value)return value;
  const controls=value.settings??value,out={},routes={'composed':'Per-program graphics','dxvk-kosmickrisp':'DXVK / KosmicKrisp','vkd3d-proton-kosmickrisp':'VKD3D-Proton / KosmicKrisp','venus-kosmickrisp':'Vulkan / KosmicKrisp'};
  if(controls.route)out.Graphics=routes[controls.route]??controls.route;
  if(controls.faster_shader_preparation!=null)out['Faster shader preparation']=controls.faster_shader_preparation?'On':'Off';
  if(controls.cold_draws)out['Cold-scene effects']=({'off':'Off','skip-until-ready':'Skip until ready','bounded':'Wait briefly, then skip'})[controls.cold_draws[0]]??controls.cold_draws[0];
  for(const key of ['sessions','worked'])if(key in value)out[key]=value[key];
  return out;
 }
 function metric(value,parent,key=''){
  if(value==null||(typeof value==='object'&&Object.keys(value).length===0)){text('p','Not enough reports',parent);return;}
  if(Array.isArray(value)){const list=document.createElement('ul');for(const item of value){const li=document.createElement('li');metric(item,li);list.append(li);}parent.append(list);return;}
  if(typeof value==='object'){const table=document.createElement('table'),body=document.createElement('tbody');for(const [key,item] of Object.entries(value)){const row=document.createElement('tr'),heading=text('th',labels[key]??key.replaceAll('_',' '),row);heading.scope='row';const cell=document.createElement('td');metric(item,cell,key);row.append(cell);body.append(row);}table.append(body);parent.append(table);return;}
  if(['worked','runs_share','share'].includes(key)&&typeof value==='number')value=Math.round(value*100)+'%';
  if(key==='tier')value=String(value).replace('/128','/128+').replace('/',' · ')+(String(value).includes('/')?' GB':'');
  if(['frame_rate_band','time_to_first_frame_band'].includes(key)&&typeof value==='string')value=value.replace('under-','Under ').replace('-up','+').replaceAll('-','–')+(key==='frame_rate_band'?' fps':' seconds');
  text('span',value,parent);
 }
 let current=null;
 const query=root.querySelector('[name=search]'),status=root.querySelector('[name=status]'),chip=root.querySelector('[name=chip]');
 function filter(){if(game)return;for(const row of root.querySelectorAll('[data-game-row]'))row.hidden=(current&&!current.has(row.dataset.gameRow))||!row.dataset.name.includes(query.value.toLowerCase())||(status.value&&row.dataset.status!==status.value)||(chip.value&&!row.dataset.chips.split('|').includes(chip.value));}
 function display(games){
  if(game){
   const g=games.find(g=>String(g.steam_app_id)===game),enough=g&&typeof g.sessions==='number';
   root.querySelector('[data-live]').textContent=enough?g.status+' · '+g.sessions+' sessions · '+Math.round(g.worked*100)+'% worked':'Not enough reports';
   for(const section of root.querySelectorAll('[data-metric]')){section.replaceChildren();const key=section.dataset.metric;metric(enough?(['working','popular'].includes(key)?settings(g[key]):g[key]):null,section,key);}
   return;
  }
  current=new Set(games.map(g=>String(g.steam_app_id)));
  for(const g of games){const row=root.querySelector('[data-game-row="'+g.steam_app_id+'"]');if(row){row.dataset.status=g.status;row.dataset.chips=(g.chips??[]).map(c=>c.tier).join('|');row.querySelector('[data-live]').textContent=g.status+' · '+g.sessions+' sessions · '+Math.round(g.worked*100)+'% worked';}}
  filter();
 }
 if(!game){for(const input of [query,status,chip])input.addEventListener('input',filter);filter();}
 if(!preview)fetch(api+'/v1/compat'+(game?'/'+game:''),{credentials:'omit',redirect:'error'}).then(r=>r.ok?r.json():Promise.reject()).then(d=>display(game?[d]:d.games)).catch(()=>{});
 const form=root.querySelector('form[data-request]');
 if(form)form.addEventListener('submit',async e=>{e.preventDefault();const message=form.querySelector('[role=status]');if(preview){message.textContent='Requests are disabled in this local preview.';return;}const id=Number(new FormData(form).get('steam_app_id'));if(!Number.isSafeInteger(id)||id<=0||id>4294967295){message.textContent='Enter a Steam app ID.';return;}try{const r=await fetch(api+'/v1/requests',{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify({steam_app_id:id}),credentials:'omit',redirect:'error'});if(!r.ok)throw Error();const d=await r.json();message.textContent=d.counted?'Request counted.':'You already requested this game today.';}catch{message.textContent='Couldn’t send the request. Try again later.';}});
}

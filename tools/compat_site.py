"""Build-only community pages from public aggregate data, never raw sessions."""
from pathlib import Path
import html
import json
import os
import subprocess
import tempfile
import time

API='https://limen-telemetry.jilrot.workers.dev'
STATUSES=('Runs','Runs with issues','Fails','Blocked by anti-cheat','Not enough reports')

LABELS={'sources':'Daily senders','worked':'Worked','runs_share':'Games that run','frame_rate_band':'Typical frame rate','frame_rate_bands':'Frame rates','tier':'Mac','time_to_first_frame_band':'Time to first frame','hours_played':'Hours played','failed-launch':'Failed launch','code':'Windows error','share':'Share of sessions'}
ROUTES={'composed':'Per-program graphics','dxvk-kosmickrisp':'DXVK / KosmicKrisp','vkd3d-proton-kosmickrisp':'VKD3D-Proton / KosmicKrisp','venus-kosmickrisp':'Vulkan / KosmicKrisp'}

def settings(value):
    """Only player-facing controls; never dump the settings wire representation."""
    if not isinstance(value,dict):return value
    controls=value.get('settings',value)
    output={}
    if controls.get('route'):output['Graphics']=ROUTES.get(controls['route'],controls['route'])
    if controls.get('faster_shader_preparation') is not None:output['Faster shader preparation']='On' if controls['faster_shader_preparation'] else 'Off'
    cold=controls.get('cold_draws')
    if isinstance(cold,list) and cold:
        output['Cold-scene effects']={'off':'Off','skip-until-ready':'Skip until ready','bounded':'Wait briefly, then skip'}.get(cold[0],cold[0])
    for key in ('sessions','sources','worked'):
        if key in value:output[key]=value[key]
    return output

def metric(value,key=''):
    """Small semantic tables, also used by the browser's safe DOM renderer."""
    escape=lambda v:html.escape(str(v),quote=True)
    if value is None or value=={} or value==[]:return '<p>Not enough reports</p>'
    if isinstance(value,dict):
        return '<table><tbody>'+''.join('<tr><th scope="row">'+escape(LABELS.get(k,k.replace('_',' ').capitalize()))+'</th><td>'+metric(v,k)+'</td></tr>' for k,v in value.items())+'</tbody></table>'
    if isinstance(value,list):
        if all(isinstance(v,dict) for v in value):
            fields=list(dict.fromkeys(k for v in value for k in v))
            return '<table><thead><tr>'+''.join('<th scope="col">'+escape(LABELS.get(k,k.replace('_',' ').capitalize()))+'</th>' for k in fields)+'</tr></thead><tbody>'+''.join('<tr>'+''.join('<td>'+metric(v.get(k),k)+'</td>' for k in fields)+'</tr>' for v in value)+'</tbody></table>'
        return '<ul>'+''.join('<li>'+metric(v)+'</li>' for v in value)+'</ul>'
    if key in ('worked','runs_share','share') and isinstance(value,(int,float)):return str(round(value*100))+'%'
    if key=='tier':value=str(value).replace('/128','/128+').replace('/',' · ') + (' GB' if '/' in str(value) else '')
    if key in ('frame_rate_band','time_to_first_frame_band') and isinstance(value,str):
        value=value.replace('under-','Under ').replace('-up','+').replace('-','–')+(' fps' if key=='frame_rate_band' else ' seconds')
    return escape(round(value,1) if isinstance(value,float) else value)

def download(url,maximum=4*1024**2,token=None):
    with tempfile.TemporaryDirectory(prefix='limen-compat-fetch-') as directory:
        target=Path(directory)/'body'
        command=['/usr/bin/curl','--disable','--silent','--fail','--proto','=https','--max-redirs','0','--connect-timeout','5','--max-time','30','--max-filesize',str(maximum),'--output',str(target)]
        if token:command+=['--header','@-']
        result=subprocess.run(command+[url],input=(('Authorization: Bearer '+token+'\n') if token else '').encode(),capture_output=True)
        if result.returncode:raise ValueError('community/store download failed')
        data=target.read_bytes()
        if len(data)>maximum:raise ValueError('community/store response too large')
        return data

def catalogue(project,preview=False):
    # Preview is explicit and is always marked; publication refuses its marker.
    token=None
    if preview:
        token=(Path.home()/'Library/Application Support/LimenDeveloper/telemetry-admin-token').read_text().strip()
    data=json.loads(download(API+('/v1/admin/compat' if preview else '/v1/compat'),token=token))
    minimum=(data.get('minimum_sessions',0),data.get('minimum_sources',0))
    if not preview and (minimum[0]<5 or minimum[1]<3):raise ValueError('public community floors missing')
    if len(data.get('games',[]))>1000:raise ValueError('community catalogue too large')
    return data

def metadata(project,appid):
    cache=project/'build/compat-store';cache.mkdir(parents=True,exist_ok=True)
    target=cache/(str(appid)+'.json')
    if not target.exists() or time.time()-target.stat().st_mtime>86400:
        try:
            data=download('https://store.steampowered.com/api/appdetails?appids='+str(appid)+'&filters=basic',1024**2)
            entry=json.loads(data).get(str(appid),{})
            if entry.get('success') and isinstance(entry.get('data',{}).get('name'),str):target.write_bytes(data)
        except (ValueError,OSError):pass
    try:
        info=json.loads(target.read_bytes())[str(appid)]['data']
        return info['name'][:200],info.get('header_image','')
    except (ValueError,OSError,KeyError):return 'Steam game '+str(appid),''

def generate(project,book,document,preview=False):
    """Return index HTML and write one Starlight page per qualifying game."""
    escape=lambda value:html.escape(str(value),quote=True)
    games=document['games'];minimum=(document['minimum_sessions'],document['minimum_sources'])
    for game in games:
        if not isinstance(game.get('steam_app_id'),int) or not 0<game['steam_app_id']<=0xffffffff or game.get('sessions',0)<minimum[0] or game.get('sources',0)<minimum[1]:raise ValueError('game below declared floors')
    assets=book/'public/community';assets.mkdir(parents=True,exist_ok=True)
    base=os.environ.get('LIMEN_DOCS_BASE','/').rstrip('/')
    (assets/'build.json').write_text(json.dumps(dict(preview=preview,minimum_sessions=minimum[0],minimum_sources=minimum[1],generated=document.get('generated'),games=len(games)))+'\n')
    (assets/'compat.js').write_bytes((project/'docs/site/compat.js').read_bytes())
    pages=book/'src/content/docs/community';pages.mkdir(parents=True,exist_ok=True)
    output=[]
    if preview:
        output.append('<aside role="note"><strong>Local preview — developer sample floors. Do not publish.</strong></aside>')
        (book/'public/.limen-compat-preview').write_text('Never publish this local preview.\n')
    output.append('<section data-compat data-preview="'+str(preview).lower()+'"><label>Search games <input name="search" type="search" /></label> <label>Status <select name="status"><option value="">All statuses</option>'+''.join('<option>'+s+'</option>' for s in STATUSES)+'</select></label> <label>Mac chip <select name="chip"><option value="">All Macs</option>'+''.join('<option>'+escape(c)+'</option>' for c in sorted({str(c['tier']) for g in games for c in g.get('chips',[])}))+'</select></label><ul>')
    for game in games:
        appid=game['steam_app_id'];name,image=metadata(project,appid);image_markup=''
        if image.startswith(('https://shared.fastly.steamstatic.com/','https://shared.akamai.steamstatic.com/','https://cdn.akamai.steamstatic.com/')):
            icon=assets/(str(appid)+'.jpg')
            try:
                content=download(image,2*1024**2)
                if content.startswith(b'\xff\xd8'):icon.write_bytes(content);image_markup='<img src="/community/'+str(appid)+'.jpg" alt="" width="184" height="86" loading="lazy" /> '
            except (ValueError,OSError):pass
        status=escape(game['status']);live=status+' · '+str(game['sessions'])+' sessions · '+str(round(game['worked']*100))+'% worked'
        output.append('<li data-game-row="'+str(appid)+'" data-name="'+escape(name.lower())+'" data-status="'+status+'" data-chips="'+escape('|'.join(str(c['tier']) for c in game.get('chips',[])))+'">'+image_markup+'<a href="/community/'+str(appid)+'/">'+escape(name)+'</a><p data-live>'+live+'</p></li>')
        detail='<section data-compat data-game="'+str(appid)+'" data-preview="'+str(preview).lower()+'"><p data-live>'+live+'</p><p>Numbers refresh from public aggregate reports when this page is viewed.</p>'
        for title,key in [('Ratings','ratings'),('Mac chip and memory','chips'),('Settings that worked','working'),('Most-used settings','popular'),('First frame','time_to_first_frame_band'),('Failures','failures'),('Windows errors','windows_errors'),('Limen versions','versions'),('Recent play','recent')]:
            value=game.get(key)
            detail+='<h2>'+title+'</h2><div data-metric="'+key+'" style="overflow-x:auto">'+metric(settings(value) if key in ('working','popular') else value,key)+'</div>'
        detail+='</section><script src="/community/compat.js" defer></script>'
        banner='\n> Local preview — developer sample floors. Do not publish.\n\n' if preview else ''
        (pages/(str(appid)+'.md')).write_text(('---\ntitle: '+json.dumps(name)+'\n---\n\n'+banner+image_markup+'\n\n'+detail+'\n\n[All compatibility reports](/community/)\n').replace('"/community/','"'+base+'/community/').replace('](/community/',']('+base+'/community/'))
    output.append('</ul>')
    if not games:output.append('<p>Not enough reports yet. Games appear after five sessions from three daily senders.</p>')
    names={g['steam_app_id']:metadata(project,g['steam_app_id'])[0] for g in games}
    def game_links(rows):
        return '<ul>'+''.join('<li><a href="/community/'+str(g['steam_app_id'])+'/">'+escape(names[g['steam_app_id']])+'</a></li>' for g in rows)+'</ul>' if rows else '<p>Not enough reports</p>'
    output.append('<h2>Mac buyer view</h2><p>These are tested games, not every game on Steam. Frame rates describe reported sessions, not a benchmark of every Mac.</p>'+metric(document.get('buyer_view')))
    output.append('<h2>Games that may need 16 GB or more</h2><p>Memory pressure was reported on 8 GB Macs, with better results on Macs with at least 16 GB. This is community guidance, not a measured minimum.</p>'+game_links(document.get('memory_guidance',[])))
    output.append('<h2>Newly working</h2>'+game_links([g for g in games if g.get('newly_working')]))
    improved={str(g['newly_working']['since_version']) for g in games if g.get('newly_working')}
    for version in sorted(improved):
        output.append('<h3>Limen '+escape(version)+'</h3>'+game_links([g for g in games if g.get('newly_working',{}) and str(g['newly_working']['since_version'])==version]))
    for days in (7,30):
        recent=[(g,next((r for r in g.get('recent',[]) if r['days']==days),None)) for g in games]
        recent=[(g,r) for g,r in recent if r]
        for title,key in [('Trending','sessions'),('Most played','hours_played')]:
            top=sorted(recent,key=lambda pair:pair[1][key],reverse=True)[:10]
            output.append('<h2>'+title+' · '+str(days)+' days</h2>'+metric([dict(game=names[g['steam_app_id']],**{key:r[key]}) for g,r in top]))
    output.append('<p>Anti-cheat data: <a href="https://github.com/AreWeAntiCheatYet/AreWeAntiCheatYet">AreWeAntiCheatYet</a>, <a href="https://github.com/AreWeAntiCheatYet/AreWeAntiCheatYet/blob/master/LICENSE">MIT licence</a>. Steam names and images are fetched only by the site builder.</p>')
    output.append('<h2>Request a game</h2><form data-request><label>Steam app ID <input name="steam_app_id" type="number" min="1" max="4294967295" required /></label> <button type="submit">Request a game</button><p role="status"></p></form></section><script src="/community/compat.js" defer></script>')
    return '\n'.join(output).replace('"/community/','"'+base+'/community/')

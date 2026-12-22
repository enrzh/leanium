import subprocess,re,json,os,sys
pages={"wikipedia":"https://en.wikipedia.org/wiki/Web_browser","hackernews":"https://news.ycombinator.com/","p100k":"/tmp/ab/p100k.html"}
cfgs={"system":("/tmp/ab_sys",{}),"mi3":("/tmp/ab_mi",{}),"mi3_pd0":("/tmp/ab_mi",{"MIMALLOC_PURGE_DELAY":"0"}),"mi2":("/tmp/ab_mi2",{})}
out=[]
for rnd in range(5):
    for pg,url in pages.items():
        for name,(bin,env) in cfgs.items():
            e=dict(os.environ);e.update(env)
            r=subprocess.run(["/usr/bin/time","-l",bin,url],capture_output=True,text=True,env=e)
            t=r.stderr
            kv=dict(re.findall(r'(\w+)=([\d.]+)',r.stdout))
            real=float(re.search(r'([\d.]+)\s+real',t)[1]);user=float(re.search(r'([\d.]+)\s+user',t)[1]);sysm=float(re.search(r'([\d.]+)\s+sys',t)[1])
            peak=int(re.search(r'(\d+)\s+peak memory footprint',t)[1])/1048576
            maxrss=int(re.search(r'(\d+)\s+maximum resident',t)[1])/1048576
            out.append(dict(page=pg,cfg=name,round=rnd,real=real,cpu=user+sysm,peak=peak,maxrss=maxrss,**{k:float(v) for k,v in kv.items()}))
    json.dump(out,open('/tmp/ab/matrix.json','w'))
print("done")

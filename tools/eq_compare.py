import numpy as np,json,sqlite3,sys,os,shutil,tempfile
sys.stdout.reconfigure(encoding='utf-8')
d=tempfile.mkdtemp(); src=r'C:\ProgramData\SteelSeries\GG\apps\sonar\db'
for f in os.listdir(src): shutil.copy(os.path.join(src,f),d)
db=sqlite3.connect(os.path.join(d,'database.db'))
def rbj(f,sr):
    if not f['enabled']: return None
    t,f0,g,q=f['type'],f['frequency'],f['gain'],f['qFactor']; A=10**(g/40); w=2*np.pi*min(f0,sr*.49)/sr; c,s=np.cos(w),np.sin(w); al=s/(2*q); sq=2*np.sqrt(A)*al
    return {'peakingEQ':([1+al*A,-2*c,1-al*A],[1+al/A,-2*c,1-al/A]),'lowShelving':([A*((A+1)-(A-1)*c+sq),2*A*((A-1)-(A+1)*c),A*((A+1)-(A-1)*c-sq)],[(A+1)+(A-1)*c+sq,-2*((A-1)+(A+1)*c),(A+1)+(A-1)*c-sq]),'highShelving':([A*((A+1)+(A-1)*c+sq),-2*A*((A-1)+(A+1)*c),A*((A+1)+(A-1)*c-sq)],[(A+1)-(A-1)*c+sq,2*((A-1)-(A+1)*c),(A+1)-(A-1)*c-sq]),'highPass':([(1+c)/2,-(1+c),(1+c)/2],[1+al,-2*c,1-al]),'lowPass':([(1-c)/2,1-c,(1-c)/2],[1+al,-2*c,1-al]),'notchFilter':([1,-2*c,1],[1+al,-2*c,1-al])}[t]
def resp(bands,fr,sr=48000):
    z=np.exp(-2j*np.pi*fr/sr); h=np.ones(len(fr),complex)
    for f in bands:
        k=rbj(f,sr)
        if k: h*=(k[0][0]+k[0][1]*z+k[0][2]*z*z)/(k[1][0]+k[1][1]*z+k[1][2]*z*z)
    return 20*np.log10(np.abs(h))
def measured(name,fr):
    x=np.fromfile(f'target/eq/{name}.in',np.float32); y=np.fromfile(f'target/eq/{name}.out',np.float32); n=2**19
    X,Y=np.fft.rfft(x,n),np.fft.rfft(y,n); ir=np.fft.irfft(Y*np.conj(X)/(np.abs(X)**2+1e-4*np.max(np.abs(X)**2)),n); p=np.argmax(np.abs(ir)); w=np.roll(ir,-p+2000)[:26000]; w[:1000]*=np.linspace(0,1,1000); w[-6000:]*=np.linspace(1,0,6000)
    H=np.abs(np.fft.rfft(w,2**18)); F=np.fft.rfftfreq(2**18,1/48000); return 20*np.log10(np.interp(fr,F,H)+1e-9)
def sel(v): return db.execute('select c.name,c.data from selected_config s join configs c on c.id=s.config_id where s.vad=?',(v,)).fetchone()
if __name__=='__main__':
    fr=np.array([25,35,50,70,100,150,225,350,500,700,920,1200,2000,3000,3780,4300,6000,8000,8500,9500,12000,15000,18000,20000.])
    base=measured('Aux',fr) if os.path.exists('target/eq/Aux.out') else 0*fr
    for n,v in(('Gaming',1),('Media',4),('Chat',2),('Aux',5)):
        name,data=sel(v); b=[json.loads(data)['parametricEQ'][f'filter{i}'] for i in range(1,11)]; m=measured(n,fr); o=resp(b,fr); o96=resp(b,fr,96000)
        print(f'\n{n}: {name}\n  Hz      '+' '.join(f'{int(x):>6}' for x in fr)); print('  Sonar   '+' '.join(f'{x:6.1f}' for x in m)); print('  ours    '+' '.join(f'{x:6.1f}' for x in o)); print('  off by  '+' '.join(f'{x:6.1f}' for x in m-o)); print('  at 96k  '+' '.join(f'{x:6.1f}' for x in m-o96))

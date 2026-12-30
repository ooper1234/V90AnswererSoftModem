#include <assert.h>
#include "call/sm_call.c"

static int classify(double frequency, double noise, int length)
{
    sm_legacy_detect_t d;sm_legacy_detect_init(&d);
    unsigned rng=42;int result=0;
    for (int i=0;i<length;i++) {
        rng=rng*1664525u+1013904223u;
        double x=.12*sin(2*SM_PI*frequency*i/8000)+noise*((rng>>16)/32768.0-1);
        int r=sm_legacy_detect_step(&d,x);if(r) result=r;
    }
    return result;
}
static void init_legacy(sm_call_t *c)
{
    sm_call_config_t cfg={0};cfg.rate=2400;cfg.use_binmodem=1;cfg.use_v90=1;cfg.echo_data=1;
    sm_call_init(c,&cfg,1);
    bm_destroy(c->bm);c->bm=NULL;c->phase=SM_CALL_HANDSHAKE;
    v22bis_restart(&c->modem);c->legacy_probe=1;
    sm_legacy_detect_init(&c->legacy_detector);
}
static void feed_silence(sm_call_t *c,int chunks)
{
    int16_t in[160]={0};
    for(int i=0;i<chunks;i++) process_audio(c,in,160);
}
/* Silence until the probe reaches this stage (the V.32 AC probe, 4 s, stands
   between V.22bis and Bell 103). */
static void feed_until(sm_call_t *c,int probe)
{
    for(int i=0;i<1200 && c->legacy_probe!=probe;i++) feed_silence(c,1);
    assert(c->legacy_probe==probe);
}
/* 0: V.23, 1: Bell 103, 2: V.21. */
static void duplex(int mode)
{
    int bell=mode==1, fsk300=mode!=0;
    sm_call_t c;init_legacy(&c);
    if(mode==1) {
        feed_until(&c,2);
    } else if(mode==2) {
        feed_until(&c,3);
    } else {
        feed_until(&c,6);assert(c.bm && strstr(bm_phase(c.bm),"V.23"));
    }
    bm_answerer *peer=mode==1 ? bm_create_bell103(0,NULL,NULL,NULL,NULL)
                    : mode==2 ? bm_create_v21(0,NULL,NULL,NULL,NULL)
                    : bm_create_v23(0,0,NULL,NULL,NULL,NULL);
    int16_t in[160]={0};
    for(int i=0;i<200;i++) {
        process_audio(&c,in,160);
        bm_service(peer);
        for(int k=0;k<160;k++) in[k]=bm_step(peer,c.txbuf[k]);
        if(c.phase==SM_CALL_DATA && bm_status(peer)==BM_CONNECTED) break;
    }
    assert(c.bm && c.phase==SM_CALL_DATA && bm_status(peer)==BM_CONNECTED);
    assert(bm_rate_tx(c.bm)==(fsk300?300:1200));
    assert(bm_rate_rx(c.bm)==(fsk300?300:75));
    assert(strstr(bm_phase(c.bm),mode==1?"Bell 103":mode==2?"V.21":"V.23"));
    (void)bell;
    assert(!bm_error_control(c.bm));
    bm_destroy(peer);bm_destroy(c.bm);
}
/* An HST caller from off hook: it hears ANSam out as its answer tone, starts
   its back channel when the tone ends, and the legacy probe takes it. */
static void hst_call(void)
{
    sm_call_t c;sm_call_config_t cfg={0};cfg.rate=2400;cfg.use_binmodem=1;cfg.use_v90=1;cfg.echo_data=1;
    sm_call_init(&c,&cfg,1);
    bm_answerer *peer=bm_create_hst(0,NULL,NULL,NULL,NULL);
    int16_t in[160]={0};
    int i;
    for(i=0;i<1500;i++) {
        process_audio(&c,in,160);
        bm_service(peer);
        for(int k=0;k<160;k++) in[k]=bm_step(peer,c.txbuf[k]);
        if(c.phase==SM_CALL_DATA && bm_status(peer)==BM_CONNECTED) break;
    }
    assert(c.bm && strstr(bm_phase(c.bm),"HST"));
    assert(c.phase==SM_CALL_DATA && bm_status(peer)==BM_CONNECTED);
    printf("HST: connected after %.2f s at %d/%d\n",i*0.02,bm_rate_tx(c.bm),bm_rate_rx(c.bm));
    assert(bm_rate_tx(c.bm)>=7200 && (bm_rate_rx(c.bm)==450 || bm_rate_rx(c.bm)==300));
    bm_destroy(peer);bm_destroy(c.bm);
}
static void preserve_v22(void)
{
    sm_call_t c;init_legacy(&c);
    int16_t in[160];
    /* 3 s: longer than any V.22 caller holds a plain carrier, shorter than
       what is taken for a Bell 202 mark. */
    for(int i=0;i<150;i++) {
        for(int k=0;k<160;k++) in[k]=(int16_t)(4000*sin(2*SM_PI*1200*(i*160+k)/8000));
        process_audio(&c,in,160);
    }
    assert(c.bm==NULL && c.legacy_v22_seen && c.legacy_probe!=2);
    assert(c.phase!=SM_CALL_DATA); /* a tone is not a connection */
}
/* A line between the two ends: delay each way, our echo, and noise. */
typedef struct { int16_t to_c[16000],to_p[16000]; int delay; double echo,noise; long t; unsigned rng; } line_t;
static int16_t hear(line_t *l,const int16_t *far,const int16_t *own)
{
    l->rng=l->rng*1664525u+1013904223u;
    double x=far[(l->t-l->delay+16000)%16000]*.5+own[(l->t-2*l->delay+16000)%16000]*l->echo;
    return sm_sat16((float)(x+l->noise*((l->rng>>16)/32768.0-1)));
}
static int prbs(void *ud) { unsigned *r=ud; *r=*r*1664525u+1013904223u; return *r>>31; }
typedef struct { unsigned char bit[200000]; int n; } sink_t;
static void sink(void *ud,int b) { sink_t *s=ud; if(b>=0 && s->n<200000) s->bit[s->n++]=(unsigned char)b; }
/* A Bell 212A caller: silent until it has heard 2225 Hz for 600 ms, then
   scrambled marks; 270 ms of ours and 774 ms more, then data. The V.22 pump
   does its line signals; it takes 2225 Hz for nothing by itself here. */
static void bell212a(int delay,double echo,double noise,int plain)
{
    static sink_t got; got.n=0;
    static line_t l; memset(&l,0,sizeof(l)); l.delay=delay;l.echo=echo;l.noise=noise;l.rng=7;
    sm_call_t c;init_legacy(&c);
    setenv("V22_V42","0",1);
    v22bis_state_t p; unsigned pr=99;
    v22bis_init(&p,true,1200,prbs,&pr,sink,&got,NULL,NULL);
    int heard=0,marks=0,seen=0;long up=0;
    int16_t in[160],pin[160],out[160];
    for(int i=0;i<3000;i++) {
        for(int k=0;k<160;k++) {
            /* process_audio works in chunks: a chunk of delay is on top. */
            in[k]=hear(&l,l.to_c,l.to_p);pin[k]=hear(&l,l.to_p,l.to_c);l.t++;
        }
        process_audio(&c,in,160);
        double q1=0,q2=0,e=1,w=2*cos(2*SM_PI*2225/8000);
        for(int k=0;k<160;k++) { double q=pin[k]+w*q1-q2;q2=q1;q1=q;e+=(double)pin[k]*pin[k]; }
        int tone=2*(q1*q1+q2*q2-w*q1*q2)/160>.7*e && e>160*1e4;
        if(!marks) {
            heard=tone ? heard+160 : 0;
            if(heard>=4800) { marks=1; p.tx.training=V22BIS_TX_TRAINING_S11; }
            memset(out,0,sizeof(out));
            if(marks) { v22bis_rx_restart(&p);p.rx.training=V22BIS_RX_TRAINING_SYMBOL_ACQUISITION; }
        } else {
            if(!tone && !seen) { seen=1;v22bis_rx_restart(&p); }
            if(seen) {
                v22bis_rx(&p,pin,160);
                /* the pump's caller expects unscrambled ones first: skip that */
                if(p.rx.training==V22BIS_RX_TRAINING_UNSCRAMBLED_ONES) { p.rx.training=V22BIS_RX_TRAINING_SCRAMBLED_ONES_AT_1200;p.rx.training_count=0; }
            }
            v22bis_tx(&p,out,160);
        }
        for(int k=0;k<160;k++) { l.to_c[(l.t+k)%16000]=out[k];l.to_p[(l.t+k)%16000]=c.txbuf[k]; }
        if(c.phase==SM_CALL_DATA && !up) up=i;
        if(up && i>up+500) break;
    }
    if(!(c.phase==SM_CALL_DATA && c.modem.bell212a)) printf("212A delay %d echo %.2f: probe %d phase %d marks %d\n",delay,echo,c.legacy_probe,c.phase,marks);
    assert(c.phase==SM_CALL_DATA && !c.bm && c.modem.bell212a && c.negotiated_rate==1200);
    assert(p.tx.training==V22BIS_TX_TRAINING_NORMAL_OPERATION && p.rx.training==V22BIS_RX_TRAINING_NORMAL_OPERATION);
    /* c sends idle ones: the caller must read nothing else once settled */
    int bad=0;for(int k=got.n-6000;k<got.n;k++) bad+=!got.bit[k];
    printf("Bell 212A: delay %d ms, echo %.2f, noise %.0f: data after %.1f s, %d wrong of 6000 bits to the caller\n",2*delay/8,echo,noise,up*.02,bad);
    assert(got.n>6000 && bad==0);
    (void)plain;unsetenv("V22_V42");
}
/* What the server's V.22 receiver makes of a 212A caller's data. */
static void bell212a_upstream(void)
{
    static sink_t got;got.n=0;v22bis_state_t a,p;unsigned pr=5;int16_t up[160],down[160];
    v22bis_init(&a,false,2400,NULL,NULL,sink,&got,NULL,NULL);a.get_bit=prbs;unsigned ar=3;a.get_bit_user_data=&ar;
    v22bis_restart_bell212a(&a);
    v22bis_init(&p,true,1200,prbs,&pr,NULL,NULL,NULL,NULL);p.tx.training=V22BIS_TX_TRAINING_S11;
    int start=0;unsigned first=0;
    for(int i=0;i<1500;i++) {
        v22bis_tx(&p,up,160);v22bis_rx(&a,up,160);v22bis_tx(&a,down,160);
        if(i==150) { p.tx.training=V22BIS_TX_TRAINING_NORMAL_OPERATION;p.tx.current_get_bit=prbs;first=pr;start=got.n; }
    }
    assert(a.rx.training==V22BIS_RX_TRAINING_NORMAL_OPERATION);
    int best=1<<30;
    for(int off=0;off<200;off++) {
        unsigned r=first;int bad=0;
        for(int k=start+off;k<start+off+20000;k++) bad+=got.bit[k]!=prbs(&r);
        if(bad<best) best=bad;
    }
    printf("Bell 212A upstream: %d wrong of 20000 bits\n",best);
    assert(best==0);
}
/* What must not be taken for a 212A caller. */
static void bell212a_rejects(void)
{
    double f[]={0,980,1050,1070,1200,1270,1300,1350,2225};
    for(unsigned j=0;j<sizeof(f)/sizeof(*f);j++) {
        v22bis_state_t a;unsigned rng=1;int16_t in[160];
        v22bis_init(&a,false,2400,NULL,NULL,NULL,NULL,NULL,NULL);v22bis_restart_bell212a(&a);
        for(int i=0;i<500;i++) {
            for(int k=0;k<160;k++) { rng=rng*1664525u+1013904223u; in[k]=(int16_t)(4000*sin(2*SM_PI*f[j]*(i*160+k)/8000)*(f[j]>0)+400*((rng>>16)/32768.0-1)); }
            v22bis_rx(&a,in,160);
            if(a.tx.training!=V22BIS_TX_TRAINING_PARKED) { printf("212A accepted %.0f Hz\n",f[j]);assert(0); }
        }
    }
}
/* A Bell 202 terminal: carrier up at mark while it hears us, then turns. */
typedef struct { const char *say;int bit,at,wait; sm_deframer_t d; char got[4000]; int n; } term_t;
static int term_get(void *ud)
{
    term_t *t=ud;
    if(t->wait>0 || !t->say || !t->say[t->at]) return 1;
    int ch=(unsigned char)t->say[t->at],b=t->bit==0?0:t->bit<=8?(ch>>(t->bit-1))&1:1;
    if(++t->bit==10) { t->bit=0;t->at++; }
    return b;
}
typedef struct { int st,n,v; } uart_t;
static void uart(uart_t *u,int b,char *out,int *len)
{
    if(!u->st) { if(!b) { u->st=1;u->n=0;u->v=0; } return; }
    if(u->n<8) { u->v|=b<<u->n++; return; }
    if(b && *len<3999) out[(*len)++]=(char)u->v;
    u->st=0;
}
static uart_t tu;
static void term_put(void *ud,int b) { term_t *t=ud;if(b>=0) uart(&tu,b,t->got,&t->n); }
static void bell202(int dedicated)
{
    static term_t t;memset(&t,0,sizeof(t));memset(&tu,0,sizeof(tu));
    sm_call_t c;
    if(dedicated) {
        sm_call_config_t cfg={0};cfg.rate=2400;cfg.use_binmodem=1;cfg.b202=1;cfg.echo_data=1;
        sm_call_init(&c,&cfg,1);
    } else init_legacy(&c);
    bm_answerer *peer=bm_create_b202(0,0,term_get,&t,term_put,&t);
    int16_t in[160]={0};int data=0,mark=dedicated?0:450;double ph=0;
    for(int i=0;i<1500;i++) {
        process_audio(&c,in,160);
        for(int k=0;k<160;k++) {
            int o=bm_step(peer,c.txbuf[k]);
            if(i<mark) { ph+=2*SM_PI*1200/8000;o=(int)(4000*sin(ph)); }
            in[k]=(int16_t)o;
        }
        if(c.phase==SM_CALL_DATA && !data) {
            data=i;
            /* the server speaks first; it must wait for the caller's carrier */
            for(const char *s="Welcome\r\n";*s;s++) sm_bitq_push_byte(&c.txbits,(uint8_t)*s);
        }
        if(data && i==(mark>data?mark:data)+150) t.say="hello there\r";
        if(c.phase==SM_CALL_HANGUP) break;
    }
    t.got[t.n]=0;
    printf("Bell 202 %s: data after %.1f s, terminal read %d characters: %.9s...\n",dedicated?"dedicated":"automatic",data*.02,t.n,t.got);
    assert(data && c.phase==SM_CALL_DATA && c.bm && strstr(bm_phase(c.bm),"Bell 202"));
    assert(t.n==9 && !strncmp(t.got,"Welcome\r\n",9));
    uint8_t up[64]={0};int n=sm_deframer_take(&c.deframer,up,63);
    printf("Bell 202: the server read %d characters: %.11s\n",n,up);
    assert(n==12 && !memcmp(up,"hello there\r",12));
    bm_destroy(peer);bm_destroy(c.bm);
}
/* A caller that says nothing until 2225 Hz has come and gone, then takes a
   turn `after` chunks later (BinModem's Bell 202). */
static void bell202_silent_caller(int after)
{
    static term_t t;memset(&t,0,sizeof(t));memset(&tu,0,sizeof(tu));
    sm_call_t c;init_legacy(&c);
    bm_answerer *peer=bm_create_b202(0,0,term_get,&t,term_put,&t);
    feed_until(&c,2);feed_until(&c,5);
    int16_t in[160]={0};int data=0;
    for(int i=0;i<1300;i++) {
        process_audio(&c,in,160);
        for(int k=0;k<160;k++) in[k]=(int16_t)bm_step(peer,c.txbuf[k]);
        if(i==after) t.say="hello there\r";
        if(c.phase==SM_CALL_DATA && !data) {
            data=i;
            for(const char *s="Welcome\r\n";*s;s++) sm_bitq_push_byte(&c.txbits,(uint8_t)*s);
        }
    }
    t.got[t.n]=0;
    uint8_t up[64]={0};int n=sm_deframer_take(&c.deframer,up,63);
    printf("Bell 202 silent caller, speaks after %.1f s: data %.1f s after 2225 Hz ended, server read %d characters\n",after*.02,data*.02,n);
    assert(data && c.bm && strstr(bm_phase(c.bm),"Bell 202") && !c.b202_unproven && !c.b202_ear);
    assert(n==12 && !memcmp(up,"hello there\r",12));
    if(t.n<9 || strcmp(t.got+t.n-9,"Welcome\r\n")) { for(int k=0;k<t.n;k++) printf("%02x ",(unsigned char)t.got[k]);puts(""); }
    assert(t.n>=9 && !strcmp(t.got+t.n-9,"Welcome\r\n"));
    bm_destroy(peer);bm_destroy(c.bm);
}
static void real_v22_startup(int rate)
{
    sm_call_t c;init_legacy(&c);
    v22bis_state_t peer;
    v22bis_init(&peer,true,rate,NULL,NULL,NULL,NULL,NULL,NULL);
    int16_t in[160]={0};
    for(int i=0;i<500;i++) {
        process_audio(&c,in,160);
        v22bis_rx(&peer,c.txbuf,160);v22bis_tx(&peer,in,160);
        if(c.phase==SM_CALL_DATA) break;
    }
    assert(c.phase==SM_CALL_DATA && !c.bm && !c.legacy_probe);
    assert(c.negotiated_rate==rate);
}
static void full_fallback_without_caller(void)
{
    sm_call_t c;sm_call_config_t cfg={0};cfg.rate=2400;cfg.use_binmodem=1;cfg.use_v90=1;cfg.echo_data=1;
    sm_call_init(&c,&cfg,1);
    feed_until(&c,6);
    assert(c.bm && strstr(bm_phase(c.bm),"V.23"));
    assert(c.phase!=SM_CALL_DATA && bm_status(c.bm)!=BM_CONNECTED);
    /* Then Bell 202 for a caller that cannot be told from nobody at all. */
    feed_silence(&c,(V23_PROBE_SAMPLES+PROBE_GAP_SAMPLES)/160+2);
    assert(c.bm && strstr(bm_phase(c.bm),"Bell 202") && c.b202_unproven);
    bm_destroy(c.bm);
}
/* A caller heard from off hook, before V.8 has run its course. `mode` is as
   for duplex(), 3 for Bell 202 with something to say after `say` chunks. */
static void early_call(int mode,int say,double latest)
{
    static term_t t;memset(&t,0,sizeof(t));memset(&tu,0,sizeof(tu));
    sm_call_t c;sm_call_config_t cfg={0};cfg.rate=2400;cfg.use_binmodem=1;cfg.use_v90=1;cfg.echo_data=1;
    sm_call_init(&c,&cfg,1);
    bm_answerer *peer=mode==3 ? bm_create_b202(0,0,term_get,&t,term_put,&t) : NULL;
    double hz=mode==1?1270:980,ph=0;int16_t in[160]={0};int i;
    for(i=0;i<1600 && c.phase!=SM_CALL_DATA;i++) {
        process_audio(&c,in,160);
        if(peer) {
            if(i==say) t.say="hello there\r";
            for(int k=0;k<160;k++) in[k]=(int16_t)bm_step(peer,c.txbuf[k]);
        } else for(int k=0;k<160;k++) { ph+=2*SM_PI*hz/8000;in[k]=i<say?0:(int16_t)(4000*sin(ph)); }
    }
    printf("early %s from %.1f s: data at %.1f s\n",mode==1?"Bell 103":mode==2?"V.21":"Bell 202",say*.02,i*.02);
    assert(c.phase==SM_CALL_DATA && c.bm && !c.b202_ear && i*.02<latest);
    assert(strstr(bm_phase(c.bm),mode==1?"Bell 103":mode==2?"V.21":"Bell 202"));
    if(peer) {
        /* The caller may only have begun. */
        for(i=0;i<100;i++) { process_audio(&c,in,160);for(int k=0;k<160;k++) in[k]=(int16_t)bm_step(peer,c.txbuf[k]); }
        uint8_t up[64]={0};
        int n=sm_deframer_take(&c.deframer,up,63);
        if(n!=12) { printf("read %d:",n);for(int k=0;k<n;k++) printf(" %02x",up[k]);puts(""); }
        assert(n==12 && !memcmp(up,"hello there\r",12));
        bm_destroy(peer);
    }
    bm_destroy(c.bm);
}
/* Nothing here is an old modem: V.8 must be let run. */
static void early_rejects(void)
{
    /* a fax's and V.25's calling tones, AA, 1200 held, and a CI-like 980/1180 */
    double f[]={0,1100,1300,1800,1200,2100,2225};
    for(unsigned j=0;j<=sizeof(f)/sizeof(*f);j++) {
        sm_call_t c;sm_call_config_t cfg={0};cfg.rate=2400;cfg.use_binmodem=1;cfg.use_v90=1;cfg.echo_data=1;
        sm_call_init(&c,&cfg,1);int16_t in[160];double ph=0;unsigned rng=3,n=0;double hz=980;
        for(int i=0;i<400;i++) {
            for(int k=0;k<160;k++,n++) {
                if(j==sizeof(f)/sizeof(*f)) { if(n%27==0) { rng=rng*1664525u+1013904223u;hz=n%8000<267||(rng>>31)?980:1180; } }
                else hz=f[j];
                rng=rng*1664525u+1013904223u;ph+=2*SM_PI*hz/8000;
                int on=hz>0 && n%8000<4000;   /* half a second on and off */
                in[k]=(int16_t)((on?4000*sin(ph):0)+60*((rng>>16)/32768.0-1));
            }
            process_audio(&c,in,160);
            if(!c.legacy_probe && c.phase!=SM_CALL_V8) { printf("early: %.0f Hz (%u) taken\n",hz,j);assert(0); }
        }
        if(c.b202_ear) b202_stop_listening(&c);
        if(c.bm) bm_destroy(c.bm);
    }
}
int main(void)
{
    setvbuf(stdout,NULL,_IOLBF,0);
    assert(classify(1270,.025,8000)==1);
    assert(classify(1262,.015,8000)==1);
    assert(classify(1278,.015,8000)==1);
    assert(classify(1200,.025,8000)==2);
    assert(classify(980,.025,8000)==3);
    assert(classify(972,.015,8000)==3);
    assert(classify(988,.015,8000)==3);
    double rejected[]={0,300,360,375,420,450,1070,1180,1300,1650,1800,1850,2100,2225,2250,2400};
    for(unsigned j=0;j<sizeof(rejected)/sizeof(*rejected);j++) assert(classify(rejected[j],.02,8000)==0);
    assert(classify(1270,0,1280)==0); /* A short tone is not enough. */
    bell212a_rejects();bell212a_upstream();
    bell212a(0,0,0,0);bell212a(800,.05,60,0);bell212a(3000,.05,60,0);
    bell202(0);bell202(1);
    bell202_silent_caller(5);bell202_silent_caller(145);bell202_silent_caller(200);bell202_silent_caller(900);
    early_rejects();
    early_call(1,220,6);early_call(2,220,6);early_call(1,0,5);
    for(int say=20;say<1300;say+=80) early_call(3,say,32);
    preserve_v22();real_v22_startup(1200);real_v22_startup(2400);
    full_fallback_without_caller();duplex(1);duplex(2);duplex(0);hst_call();
    puts("legacy startup: tone rejection, V.22 retention, Bell 103, 212A and 202, V.21, HST and V.23 handoffs passed");
}

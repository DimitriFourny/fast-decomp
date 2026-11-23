#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <stdint.h>
struct node { int key; int flags; struct node *next; char name[16]; double w; };
__attribute__((noinline)) int list_sum(struct node *p){ int s=0; for(;p;p=p->next) s+=p->key; return s; }
__attribute__((noinline)) struct node *list_find(struct node *p,const char*name){ while(p){ if(strcmp(p->name,name)==0) return p; p=p->next;} return NULL; }
__attribute__((noinline)) const char *kind_name(int k){ switch(k){case 0:return "zero";case 1:return "one";case 2:return "two";case 3:return "three";case 4:return "four";case 5:return "five";case 6:return "six";default:return "many";} }
__attribute__((noinline)) int classify(int c){ switch(c){case 'a':case 'e':case 'i':case 'o':case 'u':return 1;case ' ':case '\t':case '\n':return 2;case '0':case '1':case '2':return 3;default:return 0;} }
__attribute__((noinline)) int sw_sparse(int k,int x){ switch(k){case 10:x+=3;break;case 11:x*=2;break;case 12:x-=7;break;case 13:x^=0x55;break;case 14:x=-x;break;case 15:x>>=1;break;case 100:x=0;break;} return x; }
__attribute__((noinline)) void fill_buf(char *dst,size_t n){ char tmp[64]; memset(tmp,'x',sizeof tmp); snprintf(tmp,sizeof tmp,"n=%zu",n); memcpy(dst,tmp,n<64?n:64); }
__attribute__((noinline)) double avg(const double *v,int n){ double s=0; for(int i=0;i<n;i++) s+=v[i]; return n? s/n : 0.0; }
__attribute__((noinline)) uint32_t hash(const unsigned char *s,size_t n){ uint32_t h=2166136261u; for(size_t i=0;i<n;i++){ h^=s[i]; h*=16777619u;} return h; }
__attribute__((noinline)) int64_t divmod(int64_t a,int64_t b,int64_t *r){ *r=a%b; return a/b; }
__attribute__((noinline)) unsigned udiv10(unsigned x){ return x/10; }
__attribute__((noinline)) int smod7(int x){ return x%7; }
__attribute__((noinline)) struct node *node_new(int key,const char*name){ struct node *n=calloc(1,sizeof *n); if(!n) abort(); n->key=key; strncpy(n->name,name,sizeof n->name-1); n->w=key*1.5; return n; }
__attribute__((noinline)) int count_bits(uint64_t x){ return __builtin_popcountll(x)+__builtin_ctzll(x|1)+__builtin_clzll(x|1); }
__attribute__((noinline)) void matmul(float *c,const float *a,const float *b,int n){ for(int i=0;i<n;i++) for(int j=0;j<n;j++){ float s=0; for(int k=0;k<n;k++) s+=a[i*n+k]*b[k*n+j]; c[i*n+j]=s; } }
__attribute__((noinline)) int nested(int a,int b,int c){ int r=0; if(a>0){ if(b>0){ r=a+b; } else if(c>0){ r=a+c; } else { r=a; } } else if(b>0 && c>0){ r=b*c; } else { for(int i=0;i<10;i++){ if(i==c) break; if(i==b) continue; r+=i; } } return r; }
typedef int (*cb_t)(void*,int);
__attribute__((noinline)) int apply(cb_t cb,void*ctx,int *v,int n){ int t=0; for(int i=0;i<n;i++){ int r=cb(ctx,v[i]); if(r<0) return r; t+=r; } return t; }
__attribute__((noinline)) int parse_int(const char*s,int*out){ int sign=1; long v=0; while(*s==' ')s++; if(*s=='-'){sign=-1;s++;} if(*s<'0'||*s>'9') return -1; while(*s>='0'&&*s<='9'){ v=v*10+(*s-'0'); if(v>0x7fffffff) return -2; s++; } *out=(int)(v*sign); return 0; }
static int cb_add(void*ctx,int x){ return x+*(int*)ctx; }
int main(int argc,char**argv){ struct node *h=NULL; for(int i=1;i<argc;i++){ struct node*n=node_new(i,argv[i]); n->next=h; h=n; } int k=3; int v[4]={1,2,3,4}; char buf[64]; fill_buf(buf,argc); double d[3]={1,2,3}; int64_t r; float A[4]={1,2,3,4},B[4]={1,0,0,1},C[4]; matmul(C,A,B,2); int pi=0; parse_int(argc>1?argv[1]:"42",&pi);
 printf("%d %p %s %d %d %s %f %u %ld %u %d %d %f %d %d %d\n",list_sum(h),(void*)list_find(h,"x"),kind_name(argc),classify(argc),sw_sparse(argc,5),buf,avg(d,3),hash((unsigned char*)buf,4),(long)divmod(argc,3,&r),udiv10(argc),smod7(argc),count_bits(argc),C[0],nested(argc,2,3),apply(cb_add,&k,v,4),pi); return 0; }

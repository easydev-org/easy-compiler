#include <stdio.h>
#include <time.h>
static long work(long n){ long s=0; for(long i=0;i<n;i++) s+=i*i; return s; }
int main(){ struct timespec a,b; clock_gettime(CLOCK_MONOTONIC,&a); long r=work(200000000L); clock_gettime(CLOCK_MONOTONIC,&b);
  double ms=(b.tv_sec-a.tv_sec)*1e3+(b.tv_nsec-a.tv_nsec)/1e6; printf("%ld %.1f ms\n", r, ms); return 0; }

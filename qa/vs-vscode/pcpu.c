// pcpu PID…: CPU time used so far by each process, in milliseconds.
#include <libproc.h>
#include <mach/mach_time.h>
#include <stdio.h>
#include <stdlib.h>
int main(int c, char **v) { mach_timebase_info_data_t t; mach_timebase_info(&t);
  for (int i = 1; i < c; i++) { struct rusage_info_v2 r; if (!proc_pid_rusage(atoi(v[i]), RUSAGE_INFO_V2, (rusage_info_t *)&r)) printf("%s %.3f\n", v[i], (double)(r.ri_user_time + r.ri_system_time) * t.numer / t.denom / 1e6); } }

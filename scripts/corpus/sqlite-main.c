#include "sqlite3.h"
#include <stdio.h>
int main(int argc,char**argv){sqlite3*db; if(sqlite3_open(argc>1?argv[1]:":memory:",&db))return 1; char*e=0; sqlite3_exec(db,argc>2?argv[2]:"select 1",0,0,&e); if(e)puts(e); return sqlite3_close(db);}

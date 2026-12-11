/*
 * minihtop — a minimal process viewer modeled on htop 3.5.3's architecture.
 *
 * Design decomposition came from REA/Ghidra analysis of /usr/bin/htop
 * (see DESIGN.md). Module names below deliberately echo htop's recovered
 * function names:
 *
 *   CRT_*                       -> term_*    raw terminal handling
 *   Platform_setCPUValues etc.  -> sys_*     /proc and system queries
 *   ProcessTable_*, LinuxProcess_* -> proc_* /proc scan
 *   Meter_*, MetersPanel_*      -> meter_*   header meters
 *   Panel_*, MainPanel_*        -> panel_*   display + input
 *
 * Single file, no ncurses: rendering is direct ANSI escapes.
 */

#define _GNU_SOURCE
#include <ctype.h>
#include <dirent.h>
#include <pwd.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <strings.h>
#include <sys/ioctl.h>
#include <termios.h>
#include <time.h>
#include <unistd.h>

/* ------------------------------------------------------------------ */
/* CRT: terminal (htop CRT_init/CRT_done/CRT_readKey)                  */
/* ------------------------------------------------------------------ */

static struct termios saved_termios;
static int term_ready;

static void term_init(void) {
    if (tcgetattr(STDIN_FILENO, &saved_termios) != 0) {
        fprintf(stderr, "minihtop: not a terminal\n");
        exit(1);
    }
    struct termios raw = saved_termios;
    raw.c_lflag &= ~(ICANON | ECHO);
    raw.c_cc[VMIN] = 0;
    raw.c_cc[VTIME] = 0;
    if (tcsetattr(STDIN_FILENO, TCSANOW, &raw) != 0) {
        fprintf(stderr, "minihtop: cannot set raw mode\n");
        exit(1);
    }
    term_ready = 1;
    fputs("\x1b[?1049h\x1b[?25l\x1b[2J", stdout); /* alt screen, no cursor, clear */
}

static void term_done(void) {
    if (!term_ready)
        return;
    term_ready = 0;
    fputs("\x1b[?25h\x1b[0m\x1b[2J\x1b[H\x1b[?1049l", stdout);
    tcsetattr(STDIN_FILENO, TCSANOW, &saved_termios);
    fflush(stdout);
}

/* Non-blocking read of one byte; 0 when nothing is pending. */
static int term_read_key(void) {
    unsigned char c;
    ssize_t n = read(STDIN_FILENO, &c, 1);
    return n <= 0 ? 0 : c;
}

/* Non-blocking read of an escape sequence's two trailing bytes, if the
 * first byte was ESC. Returns 0 when no more input is pending. */
static int term_read_pair(void) {
    unsigned char seq[2];
    ssize_t n = read(STDIN_FILENO, seq, 2);
    if (n <= 0)
        return 0;
    return (seq[0] << 8) | seq[1];
}

static int term_width(void) {
    struct winsize ws = {0};
    if (ioctl(STDOUT_FILENO, TIOCGWINSZ, &ws) == 0 && ws.ws_col > 0)
        return ws.ws_col;
    return 80;
}

static int term_height(void) {
    struct winsize ws = {0};
    if (ioctl(STDOUT_FILENO, TIOCGWINSZ, &ws) == 0 && ws.ws_row > 0)
        return ws.ws_row;
    return 24;
}

/* ------------------------------------------------------------------ */
/* sys: platform layer (htop Platform_setCPUValues, ...)               */
/* ------------------------------------------------------------------ */

struct cpu_times {
    unsigned long long user, nice, system, idle, iowait, irq, softirq, steal;
};

static int sys_parse_cpu_line(const char *line, struct cpu_times *t) {
    unsigned long long v[10] = {0};
    int n = 0;
    const char *p = line;
    while (n < 10 && *p) {
        while (*p && isspace((unsigned char)*p)) p++;
        if (!*p) break;
        char *end;
        v[n] = strtoull(p, &end, 10);
        if (end == p) break;
        p = end;
        n++;
    }
    if (n < 4)
        return 0;
    t->user = v[0]; t->nice = v[1]; t->system = v[2]; t->idle = v[3];
    t->iowait = n > 4 ? v[4] : 0;
    t->irq = n > 5 ? v[5] : 0;
    t->softirq = n > 6 ? v[6] : 0;
    t->steal = n > 8 ? v[8] : 0;
    return 1;
}

/* Read /proc/stat: aggregate into *all, per-core lines into per[].
 * Returns 1 + ncore, or 0 on failure. */
static int sys_read_cpu_times(struct cpu_times *all, struct cpu_times *per, int max) {
    FILE *f = fopen("/proc/stat", "r");
    if (!f)
        return 0;
    char line[512];
    int ncore = 0, first = 1;
    while (fgets(line, sizeof line, f)) {
        if (strncmp(line, "cpu", 3) != 0)
            break;
        struct cpu_times t;
        if (!sys_parse_cpu_line(line + 3, &t))
            continue;
        if (first) {
            first = 0;
            if (all) *all = t;
        } else if (ncore < max) {
            per[ncore++] = t;
        }
    }
    fclose(f);
    return first ? 0 : 1 + ncore;
}

static unsigned long long cpu_total(const struct cpu_times *t) {
    return t->user + t->nice + t->system + t->idle + t->iowait +
           t->irq + t->softirq + t->steal;
}

static double sys_cpu_percent(const struct cpu_times *a, const struct cpu_times *b) {
    unsigned long long tot_a = cpu_total(a), tot_b = cpu_total(b);
    if (tot_b <= tot_a)
        return 0.0;
    unsigned long long idle_a = a->idle + a->iowait, idle_b = b->idle + b->iowait;
    double busy = (double)(tot_b - tot_a - (idle_b - idle_a)) / (double)(tot_b - tot_a);
    return busy * 100.0;
}

static void sys_get_loadavg(double *l1, double *l5, double *l15) {
    *l1 = *l5 = *l15 = 0.0;
    FILE *f = fopen("/proc/loadavg", "r");
    if (f) {
        if (fscanf(f, "%lf %lf %lf", l1, l5, l15) != 3)
            *l1 = *l5 = *l15 = 0.0;
        fclose(f);
    }
}

static time_t sys_get_uptime(void) {
    double up = 0;
    FILE *f = fopen("/proc/uptime", "r");
    if (f) {
        if (fscanf(f, "%lf", &up) != 1)
            up = 0;
        fclose(f);
    }
    return (time_t)up;
}

static long sys_meminfo_kb(const char *key) {
    FILE *f = fopen("/proc/meminfo", "r");
    if (!f)
        return -1;
    char line[256];
    long val = -1;
    size_t klen = strlen(key);
    while (fgets(line, sizeof line, f)) {
        if (strncmp(line, key, klen) == 0 && line[klen] == ':') {
            val = strtol(line + klen + 1, NULL, 10);
            break;
        }
    }
    fclose(f);
    return val;
}

/* ------------------------------------------------------------------ */
/* proc: process table (htop ProcessTable_goThroughEntries,            */
/* LinuxProcess_new, Process_updateComm/Process_updateCmdline)         */
/* ------------------------------------------------------------------ */

#define MAX_PROCS 4096
#define CMD_LEN 160

struct process {
    int pid;
    int ppid;
    uid_t uid;
    char user[32];
    char state;
    char command[CMD_LEN];
    unsigned long long utime, stime;
    unsigned long long vm_rss_pages;
    double cpu_percent;
    double mem_percent;
};

/* Parse /proc/[pid]/stat. comm may contain spaces/parens, so split at the
 * LAST ')' (htop's Process_updateComm does the same). v[] indexes fields
 * from state(3): ppid=4 -> v[1], utime=14 -> v[11], stime=15 -> v[12],
 * rss=24 -> v[21]. */
static int proc_parse_stat(int pid, struct process *p) {
    char path[64];
    snprintf(path, sizeof path, "/proc/%d/stat", pid);
    FILE *f = fopen(path, "r");
    if (!f)
        return 0;
    char buf[2048];
    size_t n = fread(buf, 1, sizeof buf - 1, f);
    fclose(f);
    buf[n] = '\0';

    char *rp = strrchr(buf, ')');
    if (!rp)
        return 0;
    *rp = '\0';
    p->state = rp[2];

    unsigned long long v[30];
    int cnt = 0;
    char *tok = strtok(rp + 2, " ");
    while (tok && cnt < 30) {
        v[cnt++] = strtoull(tok, NULL, 10);
        tok = strtok(NULL, " ");
    }
    if (cnt < 22)
        return 0;
    p->ppid = (int)v[1];
    p->utime = v[11];
    p->stime = v[12];
    p->vm_rss_pages = v[21];
    return 1;
}

static void proc_fill_command(int pid, struct process *p) {
    char path[64];
    snprintf(path, sizeof path, "/proc/%d/cmdline", pid);
    FILE *f = fopen(path, "r");
    if (f) {
        char buf[CMD_LEN];
        size_t n = fread(buf, 1, sizeof buf - 1, f);
        fclose(f);
        size_t out = 0;
        for (size_t i = 0; i < n && out < CMD_LEN - 1; i++) {
            if (buf[i] == '\0')
                buf[out++] = ' ';
            else
                buf[out++] = buf[i];
        }
        while (out > 0 && buf[out - 1] == ' ')
            out--;
        buf[out] = '\0';
        if (out > 0) {
            snprintf(p->command, sizeof p->command, "%s", buf);
            return;
        }
    }
    /* kernel threads have no readable cmdline: use comm */
    snprintf(path, sizeof path, "/proc/%d/comm", pid);
    f = fopen(path, "r");
    if (f) {
        if (fgets(p->command, sizeof p->command, f)) {
            size_t len = strlen(p->command);
            while (len && (p->command[len-1] == '\n' || p->command[len-1] == '\r'))
                p->command[--len] = '\0';
        }
        fclose(f);
    }
    if (p->command[0] == '\0')
        snprintf(p->command, sizeof p->command, "[%d]", pid);
}

/* One pass over /proc into out[]. prev[]/prev_n give the previous pass
 * for CPU% deltas. Returns count. */
static int proc_scan(struct process *out, const struct process *prev, int prev_n,
                     long clock_hz, long page_kb, long total_mem_kb) {
    DIR *d = opendir("/proc");
    if (!d)
        return 0;
    int count = 0;
    struct dirent *de;
    while ((de = readdir(d)) != NULL && count < MAX_PROCS) {
        if (!isdigit((unsigned char)de->d_name[0]))
            continue;
        int pid = atoi(de->d_name);
        if (pid <= 0)
            continue;

        struct process p = {0};
        p.pid = pid;

        char path[64];
        snprintf(path, sizeof path, "/proc/%d/status", pid);
        FILE *sf = fopen(path, "r");
        if (!sf)
            continue;
        char line[256];
        int have_uid = 0;
        while (fgets(line, sizeof line, sf)) {
            if (strncmp(line, "Uid:", 4) == 0) {
                p.uid = (uid_t)strtoul(line + 5, NULL, 10);
                have_uid = 1;
                break;
            }
        }
        fclose(sf);
        if (!have_uid)
            continue;
        struct passwd *pw = getpwuid(p.uid);
        snprintf(p.user, sizeof p.user, "%s", pw ? pw->pw_name : "-");

        if (!proc_parse_stat(pid, &p))
            continue;
        proc_fill_command(pid, &p);

        for (int i = 0; i < prev_n; i++) {
            if (prev[i].pid == pid) {
                unsigned long long now = p.utime + p.stime;
                unsigned long long was = prev[i].utime + prev[i].stime;
                if (now >= was && clock_hz > 0)
                    p.cpu_percent = 100.0 * (double)(now - was) / (double)clock_hz;
                break;
            }
        }
        long rss_kb = (long)p.vm_rss_pages * (page_kb > 0 ? page_kb : 4);
        p.mem_percent = total_mem_kb > 0 ? 100.0 * (double)rss_kb / (double)total_mem_kb : 0.0;

        out[count++] = p;
    }
    closedir(d);
    return count;
}

/* ------------------------------------------------------------------ */
/* meter state (htop Meter_*, MetersPanel_new)                        */
/* ------------------------------------------------------------------ */

#define MAX_CORES 64

struct meters {
    struct cpu_times prev_agg, prev_per[MAX_CORES];
    struct cpu_times cur_agg, cur_per[MAX_CORES];
    int ncore;
    int have_prev;
    double load1, load5, load15;
    time_t uptime;
    long mem_total_kb, mem_avail_kb;
};

static void meters_sample(struct meters *m) {
    int lines = sys_read_cpu_times(&m->cur_agg, m->cur_per, MAX_CORES);
    m->ncore = lines > 1 ? lines - 1 : 0;
    if (m->have_prev) {
        /* draw compares prev vs cur; now rotate */
        m->prev_agg = m->cur_agg;
        for (int i = 0; i < m->ncore; i++)
            m->prev_per[i] = m->cur_per[i];
    } else {
        m->prev_agg = m->cur_agg;
        for (int i = 0; i < m->ncore; i++)
            m->prev_per[i] = m->cur_per[i];
    }
    sys_get_loadavg(&m->load1, &m->load5, &m->load15);
    m->uptime = sys_get_uptime();
    m->mem_total_kb = sys_meminfo_kb("MemTotal");
    m->mem_avail_kb = sys_meminfo_kb("MemAvailable");
    m->have_prev = 1;
}

/* ------------------------------------------------------------------ */
/* panel: filter + sort (htop Panel_*, Table_*, Process_compare*)     */
/* ------------------------------------------------------------------ */

enum sort_key { SORT_CPU, SORT_MEM, SORT_PID, SORT_TIME };
static const char *sort_key_names[] = {"CPU%", "MEM%", "PID", "TIME+"};

static enum sort_key g_sort_key = SORT_CPU;
static int g_sort_desc = 1;

static int cmp_rows(const void *a, const void *b) {
    const struct process *pa = a, *pb = b;
    switch (g_sort_key) {
    case SORT_PID:
        return g_sort_desc ? pb->pid - pa->pid : pa->pid - pb->pid;
    default:
        break;
    }
    double va, vb;
    switch (g_sort_key) {
    case SORT_CPU:  va = pa->cpu_percent; vb = pb->cpu_percent; break;
    case SORT_MEM:  va = pa->mem_percent; vb = pb->mem_percent; break;
    default:        va = (double)(pa->utime + pa->stime);
                    vb = (double)(pb->utime + pb->stime); break;
    }
    if (va < vb) return g_sort_desc ? 1 : -1;
    if (va > vb) return g_sort_desc ? -1 : 1;
    return pa->pid - pb->pid; /* stable tiebreak */
}

/* Build the visible list: case-insensitive substring filter + sort. */
static int panel_prepare(const struct process *table, int ntable,
                         struct process *out, int max, const char *filter) {
    int n = 0;
    for (int i = 0; i < ntable && n < max; i++) {
        if (filter[0] && !strcasestr(table[i].command, filter))
            continue;
        out[n++] = table[i];
    }
    qsort(out, n, sizeof out[0], cmp_rows);
    return n;
}

/* ------------------------------------------------------------------ */
/* drawing (htop Meter_draw, Panel_draw, MainPanel_updateLabels)      */
/* ------------------------------------------------------------------ */

static void meter_bar(const char *label, double pct, int width) {
    if (pct < 0) pct = 0;
    if (pct > 100) pct = 100;
    int barw = width - 22;
    if (barw < 4) barw = 4;
    int filled = (int)(pct / 100.0 * barw + 0.5);
    printf(" \x1b[36m%-4s\x1b[0m [", label);
    for (int i = 0; i < barw; i++)
        putchar(i < filled ? '#' : '-');
    printf("] %5.1f%%", pct);
}

static void draw(const struct meters *m, const struct process *rows, int nvis,
                 int selected, const char *filter, int width, int height) {
    printf("\x1b[H");

    if (m->have_prev) {
        double cpu = sys_cpu_percent(&m->prev_agg, &m->cur_agg);
        meter_bar("CPU", cpu, width);
        printf("\n");
        int shown = 0;
        for (int i = 0; i < m->ncore && shown < 4; i++) {
            double c = sys_cpu_percent(&m->prev_per[i], &m->cur_per[i]);
            char label[8];
            snprintf(label, sizeof label, "C%d", i);
            printf(" ");
            meter_bar(label, c, (width / 2) + 2);
            shown++;
            printf("\n");
        }
        long used = m->mem_total_kb > 0 ? m->mem_total_kb - m->mem_avail_kb : 0;
        double memp = m->mem_total_kb > 0 ? 100.0 * (double)used / (double)m->mem_total_kb : 0;
        meter_bar("Mem", memp, width);
        printf("\n");
        char ubuf[32];
        time_t up = m->uptime;
        int d = (int)(up / 86400), h = (int)((up % 86400) / 3600), mi = (int)((up % 3600) / 60);
        if (d) snprintf(ubuf, sizeof ubuf, "%dd%02dh", d, h);
        else snprintf(ubuf, sizeof ubuf, "%02dh%02dm", h, mi);
        printf(" Load %5.2f %5.2f %5.2f   Up %s\n", m->load1, m->load5, m->load15, ubuf);
    }

    printf("\x1b[7m %s%s  filter:%-20s  %d shown \x1b[0m\n",
           sort_key_names[g_sort_key], g_sort_desc ? "\\ " : "/ ",
           filter, nvis);
    printf("\x1b[1m PID USER       S   CPU%%  MEM%%  TIME+   COMMAND\x1b[0m\n");

    int nrows = height - 7;
    if (nrows < 1) nrows = 1;
    for (int i = 0; i < nrows; i++) {
        printf("\x1b[%d;1H\x1b[K", 7 + i);
        if (i >= nvis)
            continue;
        const struct process *p = &rows[i];
        unsigned long long total = p->utime + p->stime;
        int tsec = (int)(total / 100); /* user Hz on Linux */
        char tbuf[16];
        snprintf(tbuf, sizeof tbuf, "%4d:%02d", tsec / 60, tsec % 60);
        if (i == selected)
            printf("\x1b[7m");
        printf("%5d %-9.9s %c  %5.1f %5.1f  %s %.40s",
               p->pid, p->user, p->state, p->cpu_percent, p->mem_percent,
               tbuf, p->command);
        if (i == selected)
            printf("\x1b[0m");
    }
    fflush(stdout);
}

static void draw_help(void) {
    printf("\x1b[H\x1b[2J");
    printf("\x1b[1mmiNiHToP\x1b[0m — minimal htop-style viewer (see DESIGN.md)\n\n");
    printf("  Up/Down, j/k   move selection\n");
    printf("  g / G          top / bottom\n");
    printf("  /              filter by command substring (Enter=apply, Esc=cancel)\n");
    printf("  s / S          cycle sort key / toggle direction\n");
    printf("  t              sort by PID (tree-ish)\n");
    printf("  k              send SIGTERM to selected process\n");
    printf("  ?              this help\n");
    printf("  q              quit\n");
    printf("\nPress any key to return.\n");
    fflush(stdout);
}

/* ------------------------------------------------------------------ */
/* main loop (htop ScreenManager_run, MainPanel)                       */
/* ------------------------------------------------------------------ */

int main(void) {
    term_init();
    atexit(term_done);

    long clock_hz = sysconf(_SC_CLK_TCK);
    if (clock_hz <= 0)
        clock_hz = 100;
    long page_kb = sysconf(_SC_PAGESIZE) / 1024;
    if (page_kb <= 0)
        page_kb = 4;
    long total_mem_kb = sys_meminfo_kb("MemTotal");

    struct meters m = {0};
    meters_sample(&m);

    static struct process table[MAX_PROCS];
    static struct process prev[MAX_PROCS];
    static struct process visible[MAX_PROCS];
    int ntable = 0, prev_n = 0;

    /* first scan: no CPU% yet */
    ntable = proc_scan(table, NULL, 0, clock_hz, page_kb, total_mem_kb);
    memcpy(prev, table, ntable * sizeof prev[0]);
    prev_n = ntable;

    struct timespec tick = {0, 500 * 1000 * 1000}; /* 500 ms */
    int selected = 0;
    int nvis = 0;
    char filter[128] = "";
    char editbuf[128] = "";
    int editing = 0;
    int show_help = 0;
    int edit_len = 0;

    for (;;) {
        if (show_help) {
            draw_help();
            int key = term_read_key();
            while (!key) { nanosleep(&tick, NULL); key = term_read_key(); }
            show_help = 0;
            continue;
        }

        if (editing) {
            int key = term_read_key();
            if (key) {
                if (key == '\r' || key == '\n') {
                    snprintf(filter, sizeof filter, "%s", editbuf);
                    selected = 0;
                    editing = 0;
                } else if (key == 27) { /* Esc: cancel */
                    editing = 0;
                } else if (key == 127 || key == 8) { /* backspace */
                    if (edit_len > 0)
                        edit_len--;
                } else if (edit_len < (int)sizeof editbuf - 1 && key >= 32 && key < 127) {
                    editbuf[edit_len++] = (char)key;
                }
                editbuf[edit_len] = '\0';
            }
            nanosleep(&tick, NULL);
            continue;
        }

        int key = term_read_key();
        if (key == 27) { /* ESC: maybe arrow key */
            int pair = term_read_pair();
            if (pair == (('[' << 8) | 'A')) { /* up */
                if (selected > 0) selected--;
            } else if (pair == (('[' << 8) | 'B')) { /* down */
                if (selected < nvis - 1) selected++;
            }
            nanosleep(&tick, NULL);
            continue;
        }
        switch (key) {
        case 'q': case 'Q':
            goto done;
        case '?':
            show_help = 1;
            continue;
        case 'j':
            if (selected < nvis - 1) selected++;
            break;
        case 'k':
            if (selected > 0) selected--;
            break;
        case 'g':
            selected = 0;
            break;
        case 'G':
            selected = nvis > 0 ? nvis - 1 : 0;
            break;
        case '/':
            editing = 1;
            edit_len = 0;
            editbuf[0] = '\0';
            break;
        case 's': {
            g_sort_key = (enum sort_key)((g_sort_key + 1) % 4);
            selected = 0;
            break;
        }
        case 'S':
            g_sort_desc = !g_sort_desc;
            selected = 0;
            break;
        case 't':
            g_sort_key = SORT_PID;
            g_sort_desc = 0;
            selected = 0;
            break;
        case 'K': { /* capital K kills the selected process */
            if (selected < nvis) {
                kill(visible[selected].pid, SIGTERM);
            }
            break;
        }
        default:
            break;
        }

        /* rescan */
        int new_n = proc_scan(table, prev, prev_n, clock_hz, page_kb,
                              total_mem_kb > 0 ? total_mem_kb : sys_meminfo_kb("MemTotal"));
        memcpy(prev, table, new_n * sizeof prev[0]);
        prev_n = new_n;
        ntable = new_n;
        total_mem_kb = m.mem_total_kb; /* refresh from meters below */

        nvis = panel_prepare(table, ntable, visible, MAX_PROCS, filter);
        if (selected >= nvis)
            selected = nvis > 0 ? nvis - 1 : 0;

        meters_sample(&m);
        total_mem_kb = m.mem_total_kb;

        draw(&m, visible, nvis, selected, filter, term_width(), term_height());

        /* filter edit line when active */
        if (editing) {
            printf("\x1b[%d;1H filter: %s\x1b[K", term_height(), editbuf);
            fflush(stdout);
        }

        nanosleep(&tick, NULL);
    }
done:
    return 0;
}
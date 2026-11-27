"""A late quit must not inspect Wine TLS after pthread has cleared it."""
from pathlib import Path
import os
import shutil
import subprocess
import tempfile
import unittest


class WineThreadExitTests(unittest.TestCase):
    def test_late_quit_is_blocked_but_live_threads_still_receive_it(self):
        compiler = os.environ.get('LIMEN_TEST_C_COMPILER') or shutil.which('clang')
        if not compiler:
            self.skipTest('clang/AddressSanitizer required')
        patch = (Path(__file__).resolve().parents[2] /
                 'patches/proton/0022-wine-block-quit-during-pthread-teardown.patch').read_text()
        additions = '\n'.join(line[1:] for line in patch.splitlines()
                              if line.startswith('+') and not line.startswith('+++'))
        program = r'''
#include <pthread.h>
#include <signal.h>
#include <stdlib.h>
#include <unistd.h>
static pthread_key_t key;
static volatile sig_atomic_t deliveries;
static void quit(int signal_number) {
    volatile int *teb = pthread_getspecific(key);
    (void)signal_number;
    if (*teb != 7) _exit(3);
    ++deliveries;
}
static void cleanup(void *teb) {
    if (pthread_getspecific(key)) _exit(4);
    /* POSIX clears this key before invoking its destructor, as in the
     * observed libc cleanup. A late server quit arrives at this point. */
    pthread_kill(pthread_self(), SIGQUIT);
    free(teb);
}
static void *worker(void *unused) {
    int *teb = malloc(sizeof(*teb));
    (void)unused;
    *teb = 7; pthread_setspecific(key, teb);
    pthread_kill(pthread_self(), SIGQUIT);
    PATCH
#ifdef __linux__
    pthread_exit(NULL);
#else
    /* Darwin blocks signals before its TSD destructors. Model Linux's
     * still-signalable cleared-key window explicitly in this host control. */
    pthread_setspecific(key, NULL);
    cleanup(teb);
    return NULL;
#endif
}
int main(void) {
    struct sigaction action = {0}; pthread_t thread; int main_teb = 7;
    action.sa_handler = quit; sigemptyset(&action.sa_mask);
    if (sigaction(SIGQUIT, &action, NULL) || pthread_key_create(&key, cleanup)) return 5;
    if (pthread_create(&thread, NULL, worker, NULL) || pthread_join(thread, NULL)) return 6;
    pthread_setspecific(key, &main_teb);
    raise(SIGQUIT);
    return deliveries != 2;
}
'''
        with tempfile.TemporaryDirectory(prefix='wine-thread-exit-') as directory:
            root = Path(directory)
            for fixed in (False, True):
                source = root / 'check.c'; source.write_text(program.replace('PATCH', additions if fixed else ''))
                binary = root / 'check'
                built = subprocess.run([compiler, '-O1', '-g', '-fsanitize=address', '-pthread',
                                        str(source), '-o', str(binary)], capture_output=True, text=True)
                self.assertEqual(built.returncode, 0, built.stderr)
                result = subprocess.run([str(binary)], capture_output=True, text=True, timeout=10)
                with self.subTest(fixed=fixed):
                    if fixed:
                        self.assertEqual(result.returncode, 0, result.stderr)
                    else:
                        self.assertNotEqual(result.returncode, 0)
                        self.assertIn('AddressSanitizer', result.stderr)


if __name__ == '__main__':
    unittest.main()

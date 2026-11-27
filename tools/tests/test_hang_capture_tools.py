"""Synthetic CPU tests. No ptrace attachment, guest, GPU, or target signals."""
import ctypes
import io
import json
import os
from pathlib import Path
import signal
import tempfile
from types import SimpleNamespace
import unittest
from unittest import mock

from tools import fence_trace_analyze as fence
from tools import guest_hang_capture as guest


def stopped(signum=signal.SIGTRAP, event=guest.PTRACE_EVENT_STOP):
    return (event << 16) | (signum << 8) | 0x7f


class FenceTraceTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.records = []
        self.analyzer = fence.Analyzer(self.temporary.name + "/state.sqlite", self.records.append)
        self.addCleanup(self.analyzer.close)
        self.clock = 100

    def event(self, event, number=1, context=17, ring=0, detail=0):
        self.clock += 1
        self.analyzer.feed(
            f"stderr: LIMEN_FENCE_TRACE time_ns={self.clock} event={event} "
            f"context={context} ring={ring} fence={number} detail={detail}\n"
        )

    def lifecycle(self, kind, context=17):
        self.analyzer.feed(fence.ACTIVITY + json.dumps(
            {"kind": kind, "context": context, "name": "Warframe"}) + "\n")

    def complete(self, number=1, ring=0):
        for event, detail in (("register", 1), ("callback", 0), ("retire", 1),
                              ("consume", 0), ("response", 0)):
            self.event(event, number, ring=ring, detail=detail)

    def branches(self):
        return [r for r in self.records if r["type"] in ("fence", "guest_wait")]

    def test_registered_without_callback(self):
        self.event("register", 81)
        self.analyzer.finish()
        row, = self.branches()
        self.assertEqual(row["branch"], fence.BRANCHES[0])
        self.assertEqual((row["context"], row["ring"], row["fence"]), (17, 0, 81))
        self.assertFalse(row["callback"])

    def test_callback_without_retirement(self):
        self.event("register")
        self.event("callback")
        self.analyzer.finish()
        row, = self.branches()
        self.assertEqual(row["branch"], fence.BRANCHES[1])
        self.assertFalse(row["retired"])
        self.assertFalse(row["consumed"])

    def test_retired_without_consumption(self):
        self.event("register")
        self.event("callback")
        self.event("retire", detail=1)
        self.analyzer.finish()
        row, = self.branches()
        self.assertEqual(row["branch"], fence.BRANCHES[1])
        self.assertTrue(row["retired"])

    def test_consumed_without_response(self):
        self.event("register")
        self.event("callback")
        self.event("retire", detail=1)
        self.event("consume")
        self.analyzer.finish()
        row, = self.branches()
        self.assertEqual(row["branch"], fence.BRANCHES[2])
        self.assertTrue(row["consumed"])

    def test_response_and_explicit_guest_wait(self):
        self.complete(91)
        self.analyzer.finish([17])
        row, = self.branches()
        self.assertEqual(row["branch"], fence.BRANCHES[3])
        self.assertEqual(row["last_response"]["fence"], 91)
        self.assertTrue(row["last_response"]["consumed_observed"])

    def test_silence_does_not_imply_guest_wait(self):
        self.complete()
        self.analyzer.finish()
        self.assertEqual(self.branches(), [])

    def test_callback_coalesces_registration_order_including_u64_wrap(self):
        high = (1 << 64) - 2
        self.event("register", high, ring=4)
        self.event("register", 1, ring=4)
        self.event("callback", 1, ring=4)
        self.event("retire", 1, ring=4, detail=2)
        for number in (high, 1):
            self.event("consume", number, ring=4)
            self.event("response", number, ring=4)
        self.analyzer.finish()
        self.assertEqual(self.branches(), [])
        self.assertEqual(self.analyzer.stats["retire_count_mismatches"], 0)

    def test_unknown_callback_does_not_cover_registered_fences(self):
        self.event("register", 1)
        self.event("callback", 99)
        self.analyzer.finish()
        self.assertEqual([(r["fence"], r["branch"]) for r in self.branches()],
                         [(1, fence.BRANCHES[0]), (99, fence.BRANCHES[1])])

    def test_context_reuse_starts_a_new_generation(self):
        self.lifecycle("created")
        self.event("register", 1)
        self.lifecycle("created")
        self.event("register", 1)
        self.event("callback", 1)
        self.analyzer.finish()
        self.assertEqual([(r["generation"], r["branch"]) for r in self.branches()],
                         [(1, fence.BRANCHES[0]), (2, fence.BRANCHES[1])])

    def test_teardown_waits_for_cancel_and_failed_responses(self):
        self.complete(1)
        self.event("register", 2)
        self.lifecycle("destroyed")
        self.event("context_cancel", detail=1)
        self.event("response", 2, detail=1)
        self.analyzer.finish([17])
        self.assertEqual(self.branches(), [])
        context = next(r for r in self.records if r["type"] == "context")
        self.assertTrue(context["cancelled"])

    def test_cancelled_unanswered_fence_is_not_a_hang_branch(self):
        self.event("register", 4)
        self.event("context_cancel")
        self.analyzer.finish()
        row, = self.branches()
        self.assertEqual(row["branch"], "cancelled_context_fence")

    def test_raw_response_ring_normalizes_only_when_unique(self):
        self.event("register", ring=0)
        self.event("consume", ring=0)
        self.event("response", ring=7)
        self.analyzer.finish()
        self.assertEqual(self.branches(), [])
        self.assertEqual(self.analyzer.stats["normalized_response_rings"], 1)

    def test_ambiguous_ring_is_not_guessed(self):
        self.event("register", ring=1)
        self.event("register", ring=2)
        self.event("response", ring=7)
        self.analyzer.finish()
        self.assertEqual(len(self.branches()), 2)
        self.assertEqual(self.analyzer.stats["ambiguous_response_rings"], 1)

    def test_duplicates_and_completed_history_are_bounded(self):
        self.analyzer.completed_limit = 8
        self.event("register", 1)
        self.event("register", 1)
        self.complete(1)
        self.event("callback", 1)
        self.event("response", 1)
        for number in range(2, 40):
            self.complete(number)
        self.assertEqual(self.analyzer.db.execute("SELECT COUNT(*) FROM fences").fetchone()[0], 0)
        self.assertEqual(len(self.analyzer.completed), 8)
        self.assertEqual(self.analyzer.stats["duplicate_completed_events"], 2)
        self.analyzer.finish()
        self.assertEqual(self.branches(), [])

    def test_completed_id_can_be_registered_again(self):
        self.complete(1)
        self.event("register", 1)
        self.analyzer.finish()
        row, = self.branches()
        self.assertEqual(row["branch"], fence.BRANCHES[0])

    def test_control_stall_retains_counts_and_blocked_commands(self):
        self.analyzer.feed(
            'LIMEN_GPU_CONTROL_STALL:reason=pending request=Some("cmd=0x207/ctx=17/fence=9/'
            'resources_first=[]/resource_count=0") pending_count=2 held_count=1 '
            'pending_first=[(519, 23, Some(Context { ring: 0 }), 5)] '
            'held_first=["cmd=0x202/ctx=17/fence=10/resources_first=[]/resource_count=0"]\n'
        )
        self.analyzer.finish()
        contexts = {r["context"]: r for r in self.records if r["type"] == "context"}
        self.assertEqual(set(contexts), {17, 23})
        self.assertEqual(contexts[17]["last_stall"]["pending_count"], 2)
        self.assertIn("cmd=0x202", contexts[17]["last_stall"]["record"])

    def test_truncated_tail_and_overlong_lines_are_counted(self):
        text = (
            "x" * (fence.MAX_LINE + 17) + "\n"
            "LIMEN_FENCE_TRACE broken\n"
            "LIMEN_FENCE_TRACE time_ns=1 event=consume context=17 ring=0 fence=1 detail=0\n"
            "LIMEN_FENCE_TRACE time_ns=2 event=response context=17 ring=0 fence=1 detail=0"
        )
        for line in fence.bounded_lines(io.StringIO(text), self.analyzer.stats):
            self.analyzer.feed(line)
        self.analyzer.finish()
        self.assertEqual(self.branches()[0]["branch"], fence.BRANCHES[2])
        self.assertEqual(self.analyzer.stats["overlong_lines"], 1)
        self.assertEqual(self.analyzer.stats["partial_final_lines"], 1)
        self.assertEqual(self.analyzer.stats["malformed_fence_records"], 1)


class GuestCaptureTests(unittest.TestCase):
    def setUp(self):
        self.signals = mock.patch.object(guest.signal, "signal", return_value=signal.SIG_DFL)
        self.signals.start()
        self.addCleanup(self.signals.stop)
        self.tracer = mock.Mock()
        self.tracer.wait_stop.return_value = stopped()
        self.tracer.registers.return_value = {"pc": 0x100, "sp": 0x200, "x29": 0x300, "x30": 0x400}
        self.tracer.stack.return_value = b"\x12" * 64

    def test_capture_reads_bounded_stack_then_detaches(self):
        result = guest.capture_thread(self.tracer, 123, 64, 0.5)
        self.assertEqual(result["registers"]["x30"], "0x400")
        self.assertEqual(result["stack"]["captured_bytes"], 64)
        self.tracer.stack.assert_called_once_with(0x200, 64)
        self.tracer.detach.assert_called_once_with(123, stopped(), 0.5)
        self.assertEqual(self.tracer.mock_calls[-1], mock.call.detach(123, stopped(), 0.5))

    def test_register_failure_still_detaches(self):
        self.tracer.registers.side_effect = OSError("synthetic register failure")
        with self.assertRaises(OSError):
            guest.capture_thread(self.tracer, 123, 64, 0.5)
        self.tracer.detach.assert_called_once_with(123, stopped(), 0.5)

    def test_stack_failure_still_reports_registers_and_detaches(self):
        self.tracer.stack.side_effect = OSError("unmapped stack")
        result = guest.capture_thread(self.tracer, 123, 64, 0.5)
        self.assertIn("unmapped stack", result["stack_error"])
        self.tracer.detach.assert_called_once()

    def test_interrupt_timeout_and_terminal_signal_each_detach(self):
        for operation, error in (("interrupt", OSError("interrupt failed")),
                                 ("wait_stop", TimeoutError("stop timeout")),
                                 ("registers", guest.CaptureInterrupted())):
            with self.subTest(operation=operation):
                self.tracer.reset_mock(side_effect=True)
                self.tracer.wait_stop.return_value = stopped()
                getattr(self.tracer, operation).side_effect = error
                with self.assertRaises(type(error)):
                    guest.capture_thread(self.tracer, 123, 64, 0.5)
                self.tracer.detach.assert_called_once()

    def test_failed_seize_does_not_detach_someone_elses_tracee(self):
        self.tracer.seize.side_effect = PermissionError("denied")
        with self.assertRaises(PermissionError):
            guest.capture_thread(self.tracer, 123, 64, 0.5)
        self.tracer.detach.assert_not_called()

    def test_detach_failure_is_fatal_to_the_tracer(self):
        self.tracer.detach.side_effect = guest.CleanupError("synthetic detach failure")
        with self.assertRaises(guest.CleanupError):
            guest.capture_thread(self.tracer, 123, 64, 0.5)

    def test_seize_never_enables_exitkill(self):
        tracer = guest.LinuxTracer.__new__(guest.LinuxTracer)
        tracer.call = mock.Mock()
        tracer.seize(123)
        tracer.call.assert_called_once_with(guest.PTRACE_SEIZE, 123, 0, 0)

    def test_detach_suppresses_only_the_synthetic_stop(self):
        for status, expected in ((stopped(), 0), (stopped(signal.SIGUSR1, 0), signal.SIGUSR1),
                                 (stopped(signal.SIGSTOP), signal.SIGSTOP)):
            with self.subTest(status=status):
                tracer = guest.LinuxTracer.__new__(guest.LinuxTracer)
                tracer.call = mock.Mock()
                tracer.detach(123, status, 0.5)
                tracer.call.assert_called_once_with(guest.PTRACE_DETACH, 123, 0, expected)

    def test_detach_recovers_an_interrupt_without_a_wait_result(self):
        tracer = guest.LinuxTracer.__new__(guest.LinuxTracer)
        tracer.call = mock.Mock()
        tracer.interrupt = mock.Mock()
        tracer.wait_stop = mock.Mock(return_value=stopped())
        tracer.detach(123, None, 0.5)
        tracer.interrupt.assert_called_once_with(123)
        tracer.wait_stop.assert_called_once_with(123, 0.5)
        tracer.call.assert_called_once_with(guest.PTRACE_DETACH, 123, 0, 0)

    def test_arm64_register_layout(self):
        regs = guest.Arm64Registers()
        regs.pc, regs.sp, regs.x[29], regs.x[30] = 1, 2, 3, 4
        self.assertEqual(ctypes.sizeof(regs), 272)
        self.assertEqual(guest.decode_registers(bytes(regs)), {"pc": 1, "sp": 2, "x29": 3, "x30": 4})
        with self.assertRaises(guest.CaptureError):
            guest.decode_registers(b"\0" * 216)

    def test_maps_uses_process_root_and_checks_inode(self):
        mapping, = guest.parse_maps("1000-2000 r-xp 0000 08:01 77 /opt/Wine\\040GE/libc.so.6\n")
        info = SimpleNamespace(st_ino=77, st_dev=os.makedev(8, 1), st_size=456)
        stat = mock.Mock(return_value=info)
        result = guest.resolve_mapping(123, mapping, stat)
        self.assertEqual(result["status"], "resolved")
        stat.assert_called_once_with("/proc/123/root/opt/Wine GE/libc.so.6")
        stat.return_value = SimpleNamespace(st_ino=78, st_dev=info.st_dev, st_size=456)
        self.assertEqual(guest.resolve_mapping(123, mapping, stat)["status"], "unresolved")

    def test_deleted_mapping_uses_map_files_without_guessing_host_path(self):
        mapping, = guest.parse_maps("1000-2000 r-xp 0000 08:01 77 /opt/dxvk/dxgi.dll (deleted)\n")
        stat = mock.Mock(side_effect=PermissionError("map_files denied"))
        result = guest.resolve_mapping(123, mapping, stat)
        self.assertEqual(result["status"], "unresolved")
        stat.assert_called_once_with("/proc/123/map_files/1000-2000")

    def test_thread_selection_keeps_main_dxvk_and_wsi_with_a_bound(self):
        with tempfile.TemporaryDirectory() as directory:
            proc = Path(directory)
            for tid, name, state in ((123, "Warframe.x64.ex", "S"),
                                     (124, "dxvk-submit", "S"), (125, "dxvk-cs", "S"),
                                     (126, "wsi-present", "S"), (127, "audio", "S"),
                                     (128, "dxvk-queue", "T")):
                task = proc / "task" / str(tid)
                task.mkdir(parents=True)
                (task / "comm").write_text(name)
                (task / "status").write_text(f"State:\t{state}\nTracerPid:\t0\nTgid:\t123\n")
            selected, skipped = guest.select_threads(proc, 123, 3)
            self.assertEqual([tid for tid, _ in selected], [123, 124, 125])
            self.assertEqual({entry["tid"] for entry in skipped}, {126, 128})

    def test_exact_process_selection_rejects_multiple_games(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for pid in (123, 124):
                proc = root / str(pid)
                proc.mkdir()
                (proc / "comm").write_text("wine64")
                (proc / "cmdline").write_bytes(b"wine64\0C:\\Warframe\\Warframe.x64.exe\0")
            with self.assertRaises(guest.CaptureError):
                guest.choose_pid(proc_root=root)
            self.assertEqual(guest.choose_pid(123, root), 123)

    def test_stack_argument_has_a_hard_limit(self):
        parse = guest.bounded_int(64, 4096)
        self.assertEqual(parse("4096"), 4096)
        for value in ("0", "4097"):
            with self.assertRaises(guest.argparse.ArgumentTypeError):
                parse(value)

    def test_watchdog_terminates_only_its_own_child(self):
        with mock.patch.object(guest.os, "pipe", return_value=(10, 11)), \
             mock.patch.object(guest.os, "fork", return_value=999), \
             mock.patch.object(guest.os, "close"), \
             mock.patch.object(guest.time, "monotonic", side_effect=[0, 21]), \
             mock.patch.object(guest, "terminate_tracer") as terminate:
            with self.assertRaises(TimeoutError):
                guest.supervise(mock.Mock(), 20)
            terminate.assert_called_once_with(999)

    def test_watchdog_signal_exit_also_terminates_only_the_tracer(self):
        with mock.patch.object(guest.os, "pipe", return_value=(10, 11)), \
             mock.patch.object(guest.os, "fork", return_value=999), \
             mock.patch.object(guest.os, "close"), \
             mock.patch.object(guest.time, "monotonic", return_value=0), \
             mock.patch.object(guest.select, "select", side_effect=guest.CaptureInterrupted()), \
             mock.patch.object(guest, "terminate_tracer") as terminate:
            with self.assertRaises(guest.CaptureInterrupted):
                guest.supervise(mock.Mock(), 20)
            terminate.assert_called_once_with(999)

    def test_watchdog_kill_fallback_targets_only_unreaped_child(self):
        with mock.patch.object(guest.os, "kill") as kill, \
             mock.patch.object(guest.os, "waitpid", return_value=(999, 0)), \
             mock.patch.object(guest.time, "monotonic", side_effect=[0, 1, 1, 1.1]):
            guest.terminate_tracer(999)
            self.assertEqual(kill.call_args_list,
                             [mock.call(999, signal.SIGTERM), mock.call(999, signal.SIGKILL)])


if __name__ == "__main__":
    unittest.main()

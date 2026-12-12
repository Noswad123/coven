"""Harness-only regression sources. Future invocation: python3 -B -m unittest ...

All process operations are mocked; no real team, process signal, build or sleep.
"""
import importlib.util
import io
from pathlib import Path
import unittest
from unittest import mock

SPEC = importlib.util.spec_from_file_location("coven_load_supervisor", Path(__file__).with_name("load_supervisor.py"))
load = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(load)


class StreamTests(unittest.TestCase):
    def stream(self, limit=load.LOG_LIMIT, **kwargs):
        log, lines = io.BytesIO(), []
        return load.Stream(None, log, limit, lines.append, **kwargs), log, lines

    def test_long_valid_line_split_across_chunks_is_delivered_exactly_once(self):
        record = b'S2_EVIDENCE={"data":"' + b'x' * 24000 + b'"}'
        stream, log, lines = self.stream()
        for start in range(0, len(record) + 1, 8192):
            stream.feed((record + b'\n')[start:start + 8192])
            self.assertLessEqual(len(stream.partial), stream.line_limit)
        stream.finish()
        stream.check_complete()
        self.assertEqual(lines, [record])
        self.assertEqual(log.getvalue(), record + b'\n')
        self.assertEqual((stream.dropped, stream.parser_dropped, stream.overlong_lines), (0, 0, 0))

    def test_file_truncation_is_distinct_and_never_parses_unsaved_chunk(self):
        stream, log, lines = self.stream(limit=5)
        stream.feed(b'one\ntwo\n')
        stream.finish()
        self.assertEqual(log.getvalue(), b'one\nt')
        self.assertEqual(lines, [])
        self.assertEqual((stream.dropped, stream.parser_dropped, stream.overlong_lines), (3, 0, 0))
        with self.assertRaisesRegex(RuntimeError, 'log file overflow'):
            stream.check_complete()

    def test_oversized_line_discards_through_newline_then_recovers_for_all_chunkings(self):
        oversized = b'x' * 12 + b'COVEN_LOAD {}'
        payload = b'ok\n' + oversized + b'\nnext\n'
        for chunk_size in (1, 3, 8, len(payload)):
            with self.subTest(chunk_size=chunk_size):
                stream, log, lines = self.stream(line_limit=8)
                for start in range(0, len(payload), chunk_size):
                    stream.feed(payload[start:start + chunk_size])
                    self.assertLessEqual(len(stream.partial), 8)
                stream.finish()
                self.assertEqual(lines, [b'ok', b'next'])
                self.assertEqual(log.getvalue(), payload)
                self.assertEqual((stream.dropped, stream.parser_dropped, stream.overlong_lines),
                                 (0, len(oversized) + 1, 1))
                with self.assertRaisesRegex(RuntimeError, 'line parser overflow'):
                    stream.check_complete()

    def test_oversized_tail_cannot_become_a_valid_metric_record(self):
        stream, _, lines = self.stream(line_limit=8)
        stream.feed(b'12345678')
        stream.feed(b'9')
        self.assertEqual(stream.parser_dropped, 9)
        self.assertEqual(stream.partial, b'')
        stream.feed(b'FAKE')
        stream.feed(b'\nreal\n')
        stream.finish()
        self.assertEqual(lines, [b'real'])
        self.assertEqual((stream.parser_dropped, stream.overlong_lines), (14, 1))

    def test_multiple_oversized_lines_exact_accounting_and_recovery(self):
        stream, log, lines = self.stream(line_limit=4)
        payload = b'aaaaa\nokay\nbbbbbb\n\nend'
        for block in (payload[:2], payload[2:13], payload[13:]):
            stream.feed(block)
        stream.finish()
        self.assertEqual(lines, [b'okay', b'', b'end'])
        self.assertEqual(log.getvalue(), payload)
        self.assertEqual((stream.dropped, stream.parser_dropped, stream.overlong_lines), (0, 13, 2))

    def test_oversized_eof_counts_entire_record_without_inventing_newline(self):
        stream, log, lines = self.stream(line_limit=4)
        for block in (b'abcd', b'e', b'fgh'):
            stream.feed(block)
        stream.finish()
        stream.finish()
        self.assertEqual(lines, [])
        self.assertEqual(log.getvalue(), b'abcdefgh')
        self.assertEqual(stream.partial, b'')
        self.assertEqual((stream.dropped, stream.parser_dropped, stream.overlong_lines), (0, 8, 1))
        with self.assertRaisesRegex(RuntimeError, 'line parser overflow'):
            stream.check_complete()

    def test_eof_exact_cap_line_empty_stream_and_finalization(self):
        for payload in (b'', b'abcd', b'abcd\n'):
            with self.subTest(payload=payload):
                stream, _, lines = self.stream(line_limit=4)
                stream.feed(payload)
                with self.assertRaisesRegex(RuntimeError, 'not finalized'):
                    stream.check_complete()
                stream.finish()
                stream.finish()
                stream.check_complete()
                self.assertEqual(lines, [] if not payload else [b'abcd'])
                with self.assertRaisesRegex(RuntimeError, 'already finalized'):
                    stream.feed(b'late')

    def test_file_and_parser_losses_are_independently_exact(self):
        stream, log, lines = self.stream(limit=8, line_limit=4)
        payload = b'abcde\nok\nx\n'
        stream.feed(payload[:6])
        stream.feed(payload[6:])
        stream.finish()
        self.assertEqual(log.getvalue(), payload[:8])
        self.assertEqual(lines, [])
        self.assertEqual((stream.dropped, stream.parser_dropped, stream.overlong_lines), (3, 6, 1))

    def test_short_write_prefix_then_remainder_precedes_callback(self):
        log, lines = io.BytesIO(), []
        counts = iter((3, 5))
        def write(data):
            self.assertEqual(lines, [])
            count = next(counts)
            return log.write(data[:count])
        sink = mock.Mock(write=mock.Mock(side_effect=write))
        stream = load.Stream(None, sink, 32, lines.append)
        stream.feed(b'one\ntwo\n')
        stream.finish()
        stream.check_complete()
        self.assertEqual(sink.write.call_count, 2)
        self.assertEqual((log.getvalue(), lines, stream.bytes), (b'one\ntwo\n', [b'one', b'two'], 8))
        self.assertFalse(stream.write_failed)

    def test_invalid_write_progress_poison_prevents_false_completion(self):
        for progress in (0, None, -1, 9, True, False, 1.5, '3'):
            with self.subTest(progress=progress):
                lines = []
                sink = mock.Mock(write=mock.Mock(return_value=progress))
                stream = load.Stream(None, sink, 32, lines.append)
                with self.assertRaisesRegex(RuntimeError, 'invalid binary log write progress'):
                    stream.feed(b'one\ntwo\n')
                self.assertEqual(stream.bytes, 0)
                self.assertEqual(stream.dropped, 0)
                self.assertEqual(lines, [])
                self.assertTrue(stream.write_failed)
                for action in (stream.finish, stream.check_complete, lambda: stream.feed(b'later\n')):
                    with self.assertRaisesRegex(RuntimeError, 'log write failed'):
                        action()

    def test_partial_write_then_invalid_progress_counts_only_acknowledged_bytes(self):
        for progress in (0, None, -1, 6):
            with self.subTest(progress=progress):
                log, lines = io.BytesIO(), []
                calls = 0
                def write(data):
                    nonlocal calls
                    calls += 1
                    return log.write(data[:3]) if calls == 1 else progress
                sink = mock.Mock(write=write)
                stream = load.Stream(None, sink, 32, lines.append)
                with self.assertRaisesRegex(RuntimeError, 'invalid binary log write progress'):
                    stream.feed(b'one\ntwo\n')
                self.assertEqual((stream.bytes, log.getvalue(), lines), (3, b'one', []))
                with self.assertRaisesRegex(RuntimeError, 'log write failed'):
                    stream.check_complete()

    def test_error_after_partial_write_poison_discards_pending_eof_record(self):
        log, lines = io.BytesIO(), []
        stream = load.Stream(None, log, 32, lines.append)
        stream.feed(b'prefix')
        calls = 0
        def write(data):
            nonlocal calls
            calls += 1
            if calls == 1:
                return log.write(data[:3])
            raise OSError('disk failure')
        stream.log = mock.Mock(write=mock.Mock(side_effect=write))
        with self.assertRaisesRegex(OSError, 'disk failure'):
            stream.feed(b'one\ntwo\n')
        self.assertEqual((stream.bytes, log.getvalue()), (9, b'prefixone'))
        self.assertEqual((stream.partial, lines), (b'', []))
        with self.assertRaisesRegex(RuntimeError, 'log write failed'):
            stream.finish()
        with self.assertRaisesRegex(RuntimeError, 'log write failed'):
            stream.check_complete()

    def test_exception_with_unreported_progress_cannot_claim_capture_complete(self):
        log, lines = io.BytesIO(), []
        def write(data):
            log.write(data[:2])
            raise OSError('unknown progress')
        stream = load.Stream(None, mock.Mock(write=write), 32, lines.append)
        with self.assertRaisesRegex(OSError, 'unknown progress'):
            stream.feed(b'one\n')
        self.assertEqual((stream.bytes, log.getvalue(), lines), (0, b'on', []))
        self.assertTrue(stream.write_failed)
        with self.assertRaisesRegex(RuntimeError, 'log write failed'):
            stream.check_complete()

    def test_short_writer_respects_file_cap_and_suppresses_later_parsing(self):
        log, lines = io.BytesIO(), []
        def write(data):
            return log.write(data[:3])
        stream = load.Stream(None, mock.Mock(write=write), 5, lines.append)
        stream.feed(b'one\ntwo\n')
        stream.feed(b'fake\n')
        stream.finish()
        self.assertEqual((stream.bytes, stream.dropped, log.getvalue()), (5, 8, b'one\nt'))
        self.assertEqual((lines, stream.parser_dropped, stream.overlong_lines), ([], 0, 0))
        self.assertFalse(stream.write_failed)
        with self.assertRaisesRegex(RuntimeError, 'log file overflow'):
            stream.check_complete()

    def test_line_limit_cannot_exceed_log_or_declared_memory_cap(self):
        for limit, line_limit in ((5, 6), (load.LOG_LIMIT * 2, load.LOG_LIMIT + 1), (5, 0)):
            with self.subTest(limit=limit, line_limit=line_limit):
                with self.assertRaisesRegex(RuntimeError, 'invalid bounded line limit'):
                    self.stream(limit=limit, line_limit=line_limit)

    def test_pump_finalizes_stream_on_eof_even_when_callback_fails(self):
        stream, _, _ = self.stream()
        stream.feed(b'last')
        stream.callback = mock.Mock(side_effect=RuntimeError('callback failed'))
        fileobj, selector, tracker = mock.Mock(), mock.Mock(), mock.Mock()
        key = mock.Mock(fileobj=fileobj, data=stream)
        selector.select.return_value = [(key, None)]
        with mock.patch.object(load.os, 'read', return_value=b''):
            with self.assertRaisesRegex(RuntimeError, 'callback failed'):
                load.pump(selector, tracker)
        self.assertTrue(stream.finished)
        stream.callback.assert_called_once_with(b'last')
        selector.unregister.assert_called_once_with(fileobj)
        fileobj.close.assert_called_once()

    def test_pump_closes_failed_writer_and_capture_stays_poisoned(self):
        stream = load.Stream(None, mock.Mock(write=mock.Mock(return_value=None)), 32, mock.Mock())
        fileobj, selector, tracker = mock.Mock(), mock.Mock(), mock.Mock()
        key = mock.Mock(fileobj=fileobj, data=stream)
        selector.select.return_value = [(key, None)]
        with mock.patch.object(load.os, 'read', return_value=b'record\n'):
            with self.assertRaisesRegex(RuntimeError, 'invalid binary log write progress'):
                load.pump(selector, tracker)
        stream.callback.assert_not_called()
        selector.unregister.assert_called_once_with(fileobj)
        fileobj.close.assert_called_once()
        with self.assertRaisesRegex(RuntimeError, 'log write failed'):
            stream.check_complete()


class LoadHarnessTests(unittest.TestCase):
    def tracker(self):
        tracker = load.OwnedProcesses.__new__(load.OwnedProcesses)
        tracker.self_token, tracker.self_fd = (1, 11), 101
        tracker.known, tracker.parents, tracker.status = {}, set(), {}
        tracker.preexisting, tracker.allow_unknown_orphans, tracker.ambiguous = set(), True, False
        return tracker

    def test_discover_parent_pid_reused_between_enumeration_and_acceptance(self):
        tracker = self.tracker()
        tracker.known[(2, 22)] = 102
        starts = {1: 11, 2: 22, 3: 33}
        def children(pid):
            if pid == 1:
                return {2}
            starts[2] = 99  # Enumerated parent has exited and its PID was recycled.
            return {3}
        with mock.patch.object(load.os, "getpid", return_value=1), \
             mock.patch.object(load, "identity", side_effect=lambda p: starts.get(p)), \
             mock.patch.object(load, "task_children", side_effect=children), \
             mock.patch.object(load, "process_parent", return_value=2), \
             mock.patch.object(load, "pidfd_alive", return_value=True), \
             mock.patch.object(load.os, "pidfd_open", return_value=103), \
             mock.patch.object(load.os, "close"), \
             mock.patch.object(load.signal, "pidfd_send_signal") as signal:
            tracker.discover()
            self.assertNotIn((3, 33), tracker.known)
            tracker.send((3, 33), 15)
            signal.assert_not_called()

    def test_dead_held_parent_pidfd_cannot_authorize_or_signal(self):
        tracker = self.tracker()
        tracker.known[(2, 22)] = 102
        with mock.patch.object(load, "identity", return_value=22), \
             mock.patch.object(load, "pidfd_alive", return_value=False), \
             mock.patch.object(load.signal, "pidfd_send_signal") as signal:
            self.assertFalse(tracker.accept_child((2, 22), (3, 33), 103))
            tracker.send((2, 22), 15)
            signal.assert_not_called()

    def test_final_empty_scan_ambiguity_prevents_absence_and_root_deletion(self):
        tracker = self.tracker()
        scans = 0
        def discover():
            nonlocal scans
            scans += 1
            if scans == 2:
                tracker.ambiguous = True
            return set()
        with mock.patch.object(tracker, "discover", side_effect=discover), \
             mock.patch.object(tracker, "reap"), \
             mock.patch.object(load.shutil, "rmtree") as delete:
            absent = tracker.empty()
            if absent:
                delete("mock-owned-root")
            self.assertFalse(absent)
            self.assertEqual(scans, 2)
            delete.assert_not_called()

    def test_owned_subreaper_orphan_requires_direct_custody_and_excludes_preexisting(self):
        tracker = self.tracker()
        starts = {1: 11, 3: 33}
        with mock.patch.object(load, "identity", side_effect=lambda p: starts[p]), \
             mock.patch.object(load, "pidfd_alive", return_value=True), \
             mock.patch.object(load, "process_parent", return_value=1), \
             mock.patch.object(load, "direct_child_custody", return_value=True):
            self.assertTrue(tracker.accept_child((1, 11), (3, 33), 103))
            tracker.preexisting.add((3, 33))
            self.assertFalse(tracker.accept_child((1, 11), (3, 33), 103))
            tracker.preexisting.clear()
            tracker.allow_unknown_orphans = False
            self.assertFalse(tracker.accept_child((1, 11), (3, 33), 103))

    def test_immediate_end_clears_early_operation_while_later_operation_is_slow(self):
        sample = {"observer_thresholds": 0}
        load.operation_notice(sample, {"operation": 0, "pid": 10, "start_us": 0})
        load.operation_notice(sample, {"operation": 0, "pid": 10, "end_us": 5_000_000, "status": "ok"}, completed=True)
        load.operation_notice(sample, {"operation": 1, "pid": 10, "start_us": 6_000_000})
        load.observe_inflight(sample, 22_000_000)
        self.assertEqual(sample["threshold_seen"], [1])
        self.assertEqual(sample["observer_thresholds"], 1)
        self.assertNotIn(0, sample["pending_operations"])

    def test_summary_never_blends_failed_unknown_endpoints_into_completed_headlines(self):
        def row(metric, start, end, status="ok", child=True):
            return dict(metric=metric, start_us=start, end_us=end, duration_us=end-start,
                        status=status, child=child, detail=0)
        def sample(outcome, rows, attempted=True):
            return dict(kind="normal", concurrency=1, outcome=outcome, rows=rows,
                        attempted=attempted, metric_dropped=0)
        samples = [sample("ok", [row("run_return", 10, 20, child=False),
                    row("semantic_completed", 30, 30), row("terminal_report", 35, 40),
                    row("resource_join", 42, 45), row("controller_reaped", 47, 50, child=False)]),
                   sample("error", [row("run_return", 10, 20, child=False),
                    row("terminal_report", 35, 1000, "error"), row("resource_join", 1000, 2000, "unknown")]),
                   sample("not_started", [], False)]
        team = load.summarize(samples, [])["teams"]["normal/1"]
        self.assertEqual(team["attempted"], 2)
        self.assertEqual(team["not_started"], 1)
        self.assertEqual(team["headline_success_only"]["terminal_report"]["n"], 1)
        self.assertEqual(team["headline_success_only"]["terminal_report"]["slowest_us"], 30)
        self.assertEqual(team["conditional_endpoint_success"]["run_return"]["n"], 2)
        self.assertEqual(team["normal_completed_cohort"]["n"], 1)
        self.assertEqual(team["time_to_failure_unknown_censored"]["error"]["n"], 1)
        self.assertEqual(team["missing_success_milestones_among_attempted"]["terminal_report"], 1)

    def test_slow_build_does_not_consume_post_build_measurement_window(self):
        window = load.measurement_window(600.0)
        self.assertEqual(window["launch_end"]-window["begin"], 900)
        self.assertEqual(window["observe_end"]-window["begin"], 1020)
        self.assertEqual(window["finish_end"]-window["begin"], 1200)

    def test_late_completed_metadata_is_not_counted_twice_or_in_fast_success_bucket(self):
        sample = dict(kind="metadata", concurrency=1, outcome="threshold", attempted=True,
                      metric_dropped=0, rows=[dict(metric="metadata_operation", start_us=0,
                      end_us=16_000_000, duration_us=16_000_000, status="ok", child=False, detail=0)])
        summary = load.summarize([sample], [])
        calls = summary["correlated_call_statistics"]["metadata/1"]
        self.assertEqual(calls["metadata_operation/late_completed/0"]["n"], 1)
        self.assertNotIn("metadata_operation/ok/0", calls)
        self.assertFalse(summary["teams"]["metadata/1"]["headline_success_only"])

    def test_shutdown_grace_is_relative_and_covers_original_cleanup_before_escalation(self):
        policy = load.shutdown_policy(1020, 1200)
        self.assertEqual(policy["grace_end"]-policy["requested"], 145)
        self.assertGreaterEqual(policy["grace_end"]-policy["requested"], 121+2+2)
        self.assertLess(policy["grace_end"], policy["reap_end"])


if __name__ == "__main__":
    unittest.main()

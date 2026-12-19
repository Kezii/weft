#!/usr/bin/env python3
"""Unit tests for all 6 Python modules in weft/py/ (no KiCad install required)."""

import json
import os
import subprocess
import sys
import tempfile
import unittest

PY_DIR = os.path.abspath(os.path.join(os.path.dirname(__file__), '..', 'weft', 'py'))
sys.path.insert(0, PY_DIR)

import ir2layout
import ir2sch
import kicad2weft
import netdiff
import netlist
import sexpr as sx
import symlib


class TestSexpr(unittest.TestCase):
    def test_roundtrip_and_escapes(self):
        for s in ['plain', 'a\tb', 'a\nb', 'a\rb', 'a"b\\c', '10kΩ']:
            self.assertEqual(sx.loads(sx.dumps(s)), s)

    def test_stray_close_paren_raises_value_error(self):
        with self.assertRaises(ValueError):
            sx.loads(')')
        with self.assertRaises(ValueError):
            sx.loads('(a))')

    def test_unclosed_paren_raises_value_error(self):
        with self.assertRaises(ValueError):
            sx.loads('(a (b)')


class TestSymlib(unittest.TestCase):
    def test_kicad_version_sort_order(self):
        paths = ['/x/10.0/sym-lib-table', '/x/9.0/sym-lib-table', '/x/8.0/sym-lib-table']
        ordered = [p.split('/')[-2] for p in sorted(paths, key=symlib._kicad_ver_key)]
        self.assertEqual(ordered, ['8.0', '9.0', '10.0'])

    def test_flatten_overrides_power_and_cycle_guard(self):
        syms = {
            'Base': sx.loads('(symbol "Base" (in_bom yes) (power) (property "Value" "Base") (symbol "Base_1_1"))'),
            'Child': sx.loads('(symbol "Child" (extends "Base") (in_bom no) (property "Value" "Child"))'),
        }
        self.assertTrue(symlib._is_power(syms, 'Child'))
        flat = symlib._flatten(syms, 'Child', 'L:Child')
        self.assertEqual(sx.value(flat, 'in_bom'), 'no')

        cyc = {
            'A': sx.loads('(symbol "A" (extends "B"))'),
            'B': sx.loads('(symbol "B" (extends "A"))'),
        }
        with self.assertRaises(KeyError):
            symlib._flatten(cyc, 'A', 'L:A')


class _StubLib:
    def __init__(self, syms):
        self._syms = syms

    def get(self, lib_id):
        return self._syms[lib_id]


class TestKicad2Weft(unittest.TestCase):
    def test_multi_unit_distinct_vs_same_unit_stacked(self):
        import io
        # Multi-unit opamp: same pin name '+' across unit 1 and unit 2 must stay distinct
        sym_multi = sx.loads(
            '(symbol "LM358" (property "Reference" "U") (property "Value" "LM358")'
            ' (symbol "LM358_1_1"'
            '  (pin input line (at 0 0 0) (length 2.54) (name "+" (effects)) (number "3" (effects)))'
            '  (pin output line (at 0 2.54 0) (length 2.54) (name "OUT" (effects)) (number "1" (effects))))'
            ' (symbol "LM358_2_1"'
            '  (pin input line (at 0 0 0) (length 2.54) (name "+" (effects)) (number "5" (effects)))'
            '  (pin output line (at 0 2.54 0) (length 2.54) (name "OUT" (effects)) (number "7" (effects))))'
            ' (symbol "LM358_0_1"'
            '  (pin power_in line (at 0 -2.54 0) (length 2.54) (name "GND" (effects)) (number "4" (effects)))))'
        )
        buf = io.StringIO()
        kicad2weft.emit(_StubLib({'Amp:LM358': sym_multi}), 'Amp:LM358', buf)
        out = buf.getvalue()
        # Unit 1 and Unit 2 OUT must NOT be merged onto `pin OUT = 1, 7`
        self.assertNotIn('1, 7', out)
        self.assertIn('OUT_1 = 1 : Out;', out)
        self.assertIn('OUT_2 = 7 : Out;', out)
        self.assertRegex(out, r'pin GND\s+= 4 : PowerIn;')

        # Same-unit KLC stacked pins with different directions keep same name
        sym_stacked = sx.loads(
            '(symbol "ESD" (property "Reference" "D") (property "Value" "ESD")'
            ' (symbol "ESD_1_1"'
            '  (pin power_in line (at 0 0 0) (length 2.54) (name "GND" (effects)) (number "3" (effects)))'
            '  (pin passive line (at 0 0 0) (length 2.54) (name "GND" (effects)) (number "8" (effects)))))'
        )
        buf_s = io.StringIO()
        kicad2weft.emit(_StubLib({'Prot:ESD': sym_stacked}), 'Prot:ESD', buf_s)
        out_s = buf_s.getvalue()
        self.assertIn('pin GND = 3 : PowerIn;', out_s)
        self.assertIn('pin GND = 8 : Passive;', out_s)

    def test_keyword_name_and_quoting(self):
        self.assertEqual(kicad2weft.part_name('Lib:part'), 'part_')
        self.assertIn('\\n', kicad2weft.quote('a\nb'))

    def test_slash_multifunction_aliases_and_collision_comments(self):
        import io
        sym = sx.loads(
            '(symbol "MCU" (property "Reference" "U") (property "Value" "MCU")'
            ' (symbol "MCU_1_1"'
            '  (pin power_in line (at 0 0 0) (length 2.54) (name "GND" (effects)) (number "1" (effects)))'
            '  (pin bidirectional line (at 0 2.54 0) (length 2.54) (name "PA5/ADC5/DAC2" (effects)) (number "2" (effects)))'
            '  (pin bidirectional line (at 0 5.08 0) (length 2.54) (name "PA8/TIM1_CH1" (effects)) (number "3" (effects)))'
            '  (pin bidirectional line (at 0 7.62 0) (length 2.54) (name "PE9/TIM1_CH1" (effects)) (number "4" (effects)))'
            '  (pin input line (at 0 10.16 0) (length 2.54) (name "ADJ/GND" (effects)) (number "5" (effects)))'
            '  (pin bidirectional line (at 0 12.7 0) (length 2.54) (name "PB9/IO" (effects)) (number "D7" (effects)))'
            '  (pin bidirectional line (at 0 15.24 0) (length 2.54) (name "PB4A/D7/IO7" (effects)) (number "M14" (effects)))'
            '  (pin input line (at 0 17.78 0) (length 2.54) (name "~{CS}" (effects)) (number "6" (effects)))'
            '  (pin input line (at 0 20.32 0) (length 2.54) (name "RAS#" (effects)) (number "7" (effects)))'
            '  (pin bidirectional line (at 0 22.86 0) (length 2.54) (name "~{WP}/IO_{2}" (effects)) (number "8" (effects)))'
            '  (pin bidirectional line (at 0 25.4 0) (length 2.54) (name "TX1+" (effects)) (number "9" (effects)))'
            '  (pin bidirectional line (at 0 27.94 0) (length 2.54) (name "TX1-" (effects)) (number "10" (effects)))))'
        )
        buf = io.StringIO()
        kicad2weft.emit(_StubLib({'Mcu:MCU': sym}), 'Mcu:MCU', buf)
        out = buf.getvalue()
        self.assertIn('alias PA5, ADC5, DAC2 = "PA5/ADC5/DAC2";', out)
        self.assertIn('alias PA8 = "PA8/TIM1_CH1";', out)
        self.assertIn('alias PE9 = "PE9/TIM1_CH1";', out)
        self.assertIn('alias ADJ = "ADJ/GND";', out)
        self.assertIn('alias PB4A, IO7 = "PB4A/D7/IO7";', out)
        self.assertIn('alias CS_N = "~{CS}";', out)
        self.assertIn('alias RAS_N = "RAS#";', out)
        self.assertIn('alias WP_N, IO2 = "~{WP}/IO_{2}";', out)
        self.assertIn('alias TX1_P = "TX1+";', out)
        self.assertIn('alias TX1_N = "TX1-";', out)
        self.assertNotIn('alias TIM1_CH1', out.split('//')[0])
        self.assertIn('// ambiguous alias: TIM1_CH1 ("PA8/TIM1_CH1", "PE9/TIM1_CH1")', out)
        self.assertIn('// skipped alias GND on "ADJ/GND": already a pin name', out)
        self.assertIn('// skipped alias D7 on "PB4A/D7/IO7": already a pin name', out)


class TestIr2Sch(unittest.TestCase):
    def _write_sym_and_ir(self, tmp, pins_sexpr, comp):
        sym_path = os.path.join(tmp, 'Test.kicad_sym')
        with open(sym_path, 'w', encoding='utf-8') as f:
            f.write(
                '(kicad_symbol_lib (version 20231120) (generator "test")'
                ' (symbol "Part"'
                '  (property "Reference" "U")'
                '  (property "Value" "Part")'
                '  (property "Datasheet" "https://example.com/ds.pdf")'
                f'  (symbol "Part_1_1" {pins_sexpr})))'
            )
        ir_path = os.path.join(tmp, 'in.ir.json')
        with open(ir_path, 'w', encoding='utf-8') as f:
            json.dump({'version': 0, 'top': 'Root', 'ports': ['VCC'], 'components': [comp], 'nets': []}, f)
        return sym_path, ir_path

    def test_hide_syntax_prefix_datasheet_fallback_and_prop_dedup(self):
        with tempfile.TemporaryDirectory() as tmp:
            sym, ir = self._write_sym_and_ir(
                tmp,
                '(pin passive line (at 0 0 0) (length 2.54) (name "A" (effects)) (number "1" (effects)))'
                '(pin passive line (at 0 2.54 0) (length 2.54) (name "B" (effects)) (number "2" (effects)))',
                {
                    'ref': 'TP1A',
                    'prefix': 'TP',
                    'path': 'Sub/TP(VCC,GND)',
                    'part': 'Part',
                    'lib_id': 'Test:Part',
                    'value': '10k',
                    'footprint': 'R_0402',
                    'fitted': True,
                    'fields': {'Footprint': 'IGNORED_DUP', 'LCSC': 'C123'},
                    'symbol_pins': [['1', 'A', 'Passive'], ['2', 'B', 'Passive']],
                    'pins': {'1': 'VCC', '2': 'GND'},
                    'nc': [],
                },
            )
            out_path = os.path.join(tmp, 'out.kicad_sch')
            r = subprocess.run(
                [sys.executable, os.path.join(PY_DIR, 'ir2sch.py'), ir, '-o', out_path, '-s', f'Test={sym}', '--sheet'],
                capture_output=True,
                text=True,
            )
            self.assertEqual(r.returncode, 0, r.stderr)
            with open(out_path, encoding='utf-8') as f:
                text = f.read()
            # Explicit prefix used for sheet unannotated reference (TP?, not TP1A?)
            self.assertIn('(property "Reference" "TP?"', text)
            # Datasheet falls back to symbol property
            self.assertIn('(property "Datasheet" "https://example.com/ds.pdf"', text)
            # Duplicate capitalized Footprint field is not emitted twice
            self.assertEqual(text.count('(property "Footprint"'), 1)
            self.assertIn('(property "LCSC" "C123"', text)
            # KiCad 8/9/10-compatible hidden property under version 20250114
            self.assertIn('(hide yes)', text)

    def test_tilde_datasheet_sentinel_is_stripped(self):
        with tempfile.TemporaryDirectory() as tmp:
            sym_path = os.path.join(tmp, 'T.kicad_sym')
            with open(sym_path, 'w', encoding='utf-8') as f:
                f.write(
                    '(kicad_symbol_lib (version 20231120) (generator "test")'
                    ' (symbol "P" (property "Reference" "R") (property "Value" "P") (property "Datasheet" "~")'
                    '  (symbol "P_1_1"'
                    '   (pin passive line (at 0 0 0) (length 2.54) (name "1" (effects)) (number "1" (effects))))))'
                )
            ir_path = os.path.join(tmp, 'in.ir.json')
            with open(ir_path, 'w', encoding='utf-8') as f:
                json.dump(
                    {
                        'version': 0,
                        'top': 'Root',
                        'ports': [],
                        'components': [
                            {
                                'ref': 'R1',
                                'prefix': 'R',
                                'path': 'R(A)',
                                'part': 'P',
                                'lib_id': 'T:P',
                                'value': '',
                                'footprint': '',
                                'fitted': True,
                                'fields': {'Footprint': 'R_0402'},
                                'symbol_pins': [['1', '1', 'Passive']],
                                'pins': {'1': 'A'},
                                'nc': [],
                            }
                        ],
                        'nets': [],
                    },
                    f,
                )
            out_path = os.path.join(tmp, 'out.kicad_sch')
            r = subprocess.run(
                [sys.executable, os.path.join(PY_DIR, 'ir2sch.py'), ir_path, '-o', out_path, '-s', f'T={sym_path}'],
                capture_output=True,
                text=True,
            )
            self.assertEqual(r.returncode, 0, r.stderr)
            with open(out_path, encoding='utf-8') as f:
                text = f.read()
            self.assertIn('(property "Datasheet" ""', text)
            self.assertIn('(property "Footprint" "R_0402"', text)

    def test_uid_deterministic(self):
        self.assertEqual(ir2sch.uid('stem', 'root'), ir2sch.uid('stem', 'root'))
        self.assertNotEqual(ir2sch.uid('a', 'pin', '1'), ir2sch.uid('a', 'nc', '1'))

    def test_in_bom_false_keeps_dnp_no(self):
        with tempfile.TemporaryDirectory() as tmp:
            sym, ir = self._write_sym_and_ir(
                tmp,
                '(pin passive line (at 0 0 0) (length 2.54) (name "1" (effects)) (number "1" (effects)))',
                {
                    'ref': 'H1',
                    'prefix': 'H',
                    'path': 'H1',
                    'part': 'Part',
                    'lib_id': 'Test:Part',
                    'value': 'Hole',
                    'footprint': 'Hole_M2',
                    'fitted': True,
                    'in_bom': False,
                    'fields': {},
                    'symbol_pins': [['1', '1', 'Passive']],
                    'pins': {'1': 'VCC'},
                    'nc': [],
                },
            )
            out_path = os.path.join(tmp, 'hole.kicad_sch')
            r = subprocess.run(
                [sys.executable, os.path.join(PY_DIR, 'ir2sch.py'), ir, '-o', out_path, '-s', f'Test={sym}'],
                capture_output=True,
                text=True,
            )
            self.assertEqual(r.returncode, 0, r.stderr)
            with open(out_path, encoding='utf-8') as f:
                text = f.read()
            self.assertIn('(in_bom no)', text)
            self.assertIn('(dnp no)', text)


class TestNetlistAndNetdiff(unittest.TestCase):
    def test_value_normalization(self):
        self.assertEqual(netdiff.norm_value('4k7'), netdiff.norm_value('4.7k'))
        self.assertEqual(netdiff.norm_value('10kΩ'), netdiff.norm_value('10kOHM'))
        self.assertEqual(netdiff.norm_value('100nF'), netdiff.norm_value('0.1u'))
        self.assertEqual(netdiff.norm_value('10R'), netdiff.norm_value('10'))
        self.assertNotEqual(netdiff.norm_value('10RR'), netdiff.norm_value('10'))
        self.assertEqual(netdiff.norm_lib('Device:C_Small'), 'Device:C')
        self.assertEqual(netdiff.norm_lib('Device:C_Small', strict_lib=True), 'Device:C_Small')
        self.assertEqual(netdiff.norm_lib('Other:C_Small'), 'Other:C_Small')

    def test_netlist_parses_dnp_and_netdiff_detects_mismatch(self):
        def make_net(dnp):
            dnp_attr = '(property (name "dnp") (value ""))' if dnp else ''
            return (
                '(export (version "E")'
                f' (components (comp (ref "R1") (value "10k") (footprint "R_0402") (libsource (lib "Device") (part "R")) {dnp_attr}))'
                ' (nets (net (code "1") (name "A") (node (ref "R1") (pin "1")))'
                '       (net (code "2") (name "B") (node (ref "R1") (pin "2")))))'
            )

        with tempfile.TemporaryDirectory() as tmp:
            p1 = os.path.join(tmp, 'a.net')
            p2 = os.path.join(tmp, 'b.net')
            with open(p1, 'w', encoding='utf-8') as f:
                f.write(make_net(False))
            with open(p2, 'w', encoding='utf-8') as f:
                f.write(make_net(True))
            comps1, _ = netlist.load(p1)
            comps2, _ = netlist.load(p2)
            self.assertFalse(comps1['R1'].dnp)
            self.assertTrue(comps2['R1'].dnp)
            r_diff = subprocess.run([sys.executable, os.path.join(PY_DIR, 'netdiff.py'), p1, p2], capture_output=True, text=True)
            self.assertNotEqual(r_diff.returncode, 0)
            self.assertIn('[DNP]', r_diff.stdout)
            r_same = subprocess.run([sys.executable, os.path.join(PY_DIR, 'netdiff.py'), p1, p1], capture_output=True, text=True)
            self.assertEqual(r_same.returncode, 0, r_same.stdout)


class TestIr2Layout(unittest.TestCase):
    SAMPLE_IR = {
        'version': 0,
        'top': 'Root',
        'ports': [],
        'components': [],
        'nets': [],
        'layout': {
            'netclasses': [
                {
                    'name': 'PowerPlane',
                    'clearance_mm': 0.2,
                    'route': 'plane',
                },
                {
                    'name': 'UsbSs',
                    'diff_impedance_ohm': 90.0,
                    'skew_ps': 5.0,
                    'width_mm': 0.12,
                    'min_width_mm': 0.1,
                    'diff_gap_mm': 0.15,
                    'max_vias': 2,
                    'return_vias': True,
                    'layers': 'outer',
                },
            ],
            'net_assignments': {
                '+3.3V': 'PowerPlane',
                'GND': 'PowerPlane',
                'ss_tx_p': 'UsbSs',
                'ss_tx_n': 'UsbSs',
            },
            'single_ended_ohm': {'clk_50m': 50.0},
            'diff_pairs': [
                {'name': 'ck', 'p': 'ck0_p', 'n': 'ck0_n', 'diff_impedance_ohm': 100.0, 'skew_mm': 0.1},
                {'name': 'ck', 'p': 'ck1_p', 'n': 'ck1_n', 'diff_impedance_ohm': 100.0, 'skew_ps': 5.0},
            ],
            'xnets': [{'nets': ['dimm_dq_0', 'fpga_dq_0'], 'components': ['R1']}],
            'pair_series': [['C1', 'C2']],
            'match_groups': [
                {'name': 'uhsif', 'tol_mm': 2.5, 'members': [['d0'], ['d1']]},
                {'name': 'lane0', 'tol_mm': 1.2, 'members': [['fpga_dq_0', 'dimm_dq_0'], ['fpga_dq_1', 'dimm_dq_1']]},
            ],
            'proximity': [{'ref': 'C10', 'pads': ['1'], 'near': 'U1', 'near_pads': ['A1'], 'max_mm': 2.0}],
            'flows': [{'name': 'usb_flow', 'stages': [['J1'], ['U2'], ['U3']]}],
            'kelvin': [{'ref': 'U4', 'pad': 'FB', 'target_net': '+3.3V'}],
            'keep_away': [{'a': ['SW'], 'b': ['FB'], 'gap_mm': 2.0}],
            'swappable_pins': [{'ref': 'U1', 'group': 'dq_0', 'pins': [['A2', 'fpga_dq_0'], ['A3', 'fpga_dq_1']]}],
            'swappable_packs': [{'ref': 'R1', 'channels': [['1', '8'], ['2', '7']]}],
            'swappable_polarity': [{'p': 'ss_tx_p', 'n': 'ss_tx_n'}],
            'rooms': [{'name': 'Power/Buck3V3', 'refs': ['U4', 'L1', 'C20']}],
            'replicate': [{'module': 'Ddr3Slot', 'channels': [['U10', 'R10'], ['U11', 'R11']]}],
        },
    }

    def test_render_dru_constraints_and_unique_rule_names(self):
        dru = ir2layout.render_dru(self.SAMPLE_IR)
        self.assertIn('(version 1)', dru)
        self.assertIn('(layer outer)', dru)
        self.assertIn('(constraint track_width (min 0.1mm) (opt 0.12mm))', dru)
        self.assertIn('(constraint diff_pair_gap (min 0.15mm) (opt 0.15mm))', dru)
        self.assertIn('(constraint via_count (max 2))', dru)
        self.assertIn('(rule "diff_skew_ck"', dru)
        self.assertIn('(rule "diff_skew_ck_2"', dru)
        self.assertIn('(constraint skew (max 0.8mm))', dru)  # 5 ps * 0.16 mm/ps
        self.assertIn('(rule "match_lane0_seg1"', dru)
        self.assertIn('(rule "match_lane0_seg2"', dru)
        self.assertIn("A.NetName == 'SW' && B.NetName == 'FB'", dru)
        self.assertIn('(constraint clearance (min 2mm))', dru)

    def test_cli_exports_dru_and_krt_bundle(self):
        with tempfile.TemporaryDirectory() as tmp:
            ir_path = os.path.join(tmp, 'sample.ir.json')
            with open(ir_path, 'w', encoding='utf-8') as f:
                json.dump(self.SAMPLE_IR, f)
            dru_path = os.path.join(tmp, 'out.kicad_dru')
            self.assertEqual(ir2layout.main([ir_path, '--format', 'dru', '-o', dru_path]), 0)
            self.assertTrue(os.path.isfile(dru_path))

            krt_dir = os.path.join(tmp, 'krt')
            self.assertEqual(ir2layout.main([ir_path, '--format', 'krt', '-o', krt_dir]), 0)
            with open(os.path.join(krt_dir, 'floorplan.json'), encoding='utf-8') as f:
                fp = json.load(f)
            with open(os.path.join(krt_dir, 'groups.json'), encoding='utf-8') as f:
                gr = json.load(f)
            with open(os.path.join(krt_dir, 'routing.krt.json'), encoding='utf-8') as f:
                rt = json.load(f)
            self.assertEqual(fp['kind'], 'floorplan-intent')
            self.assertEqual(fp['proximity'][0]['near_pads'], ['A1'])
            self.assertEqual(fp['chains'][0]['stages'], [['J1'], ['U2'], ['U3']])
            self.assertEqual(fp['pair_series'], [['C1', 'C2']])
            self.assertEqual(gr, {'Power/Buck3V3': ['U4', 'L1', 'C20']})
            self.assertEqual(rt['plane_nets'], ['+3.3V', 'GND'])
            self.assertEqual(len(rt['swappable_pins']), 1)
            self.assertEqual(len(rt['swappable_packs']), 1)
            self.assertEqual(len(rt['swappable_polarity']), 1)


if __name__ == '__main__':
    unittest.main()

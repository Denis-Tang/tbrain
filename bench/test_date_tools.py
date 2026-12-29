"""Offline checks for the arithmetic and ambiguity boundaries used in the QA study."""
import unittest

from bench_date_tools import clerk, inline, register
from bench_gap_audit import check


class DateToolsTest(unittest.TestCase):
    def test_elapsed_calendar_days(self):
        self.assertEqual(inline({'gap':['2024-03-01','2024-02-28']}), '2 days')
        self.assertEqual(inline({'gap':['2023-12-28','2024-01-13'],'unit':'weeks'}), '2 weeks and 2 days')
        self.assertEqual(inline({'sum':[2,4],'unit':'weeks'}), '6 weeks')

    def test_no_fabricated_precision(self):
        for action in ({'gap':['2023-02-29','2023-03-01']}, {'gap':['2023-01','2023-02']},
                       {'first':[['a','2024-01-01'],['b','2024-01-01']]}, {'sum':[True,3]},
                       {'gap':['2024-01-01','2024-02-01'],'unit':'months'}):
            with self.subTest(action=action), self.assertRaises(ValueError):
                inline(action)

    def test_clerk_does_not_count_repeated_source_or_sort_missing_dates(self):
        item = {'id':'S1:U2','date':'2024-03-01','val':1}
        with self.assertRaises(ValueError):
            clerk([item,item])
        self.assertEqual(clerk([item,{'id':'S2:U1'}]), {'count':2})
        out = clerk([item,dict(item,id='S2:U1')])
        self.assertIsNone(out['first'])
        self.assertIsNone(out['last'])
        self.assertEqual(out['span_days'],0)

    def test_gap_audit_flags_arithmetic_not_event_identity(self):
        line = '14 days passed from April 15, 2023 to April 21, 2023.'
        self.assertEqual(check(line)['elapsed'],6)
        self.assertIsNone(check(line.replace('days','business days')))
        self.assertIsNone(check(line.replace('14 days','about 14 days')))
        self.assertIsNone(check(line+' Another date: 2023-05-01.'))

    def test_preserve_message_and_mention_distinction(self):
        text = 'S3\n[USER] U2 2024-04-21 08:00\n（日期：“last Monday”= 2024-04-15）'
        index = register(text)
        self.assertIn('2024-04-15 S3:U2/mention',index)
        self.assertIn('2024-04-21 S3:U2/said',index)
        self.assertIn('1->2:6d',index)


if __name__=='__main__':
    unittest.main()

from pathlib import Path
import tempfile
import unittest
from unittest import mock
import compat_site

ROOT=Path(__file__).resolve().parents[2]
class CompatibilitySite(unittest.TestCase):
    def test_only_floored_aggregate_pages_and_marked_preview(self):
        game=dict(steam_app_id=570,sessions=5,sources=3,status='Runs',worked=1,chips=[],ratings={},versions=[],recent=[])
        doc=dict(minimum_sessions=5,minimum_sources=3,games=[game],buyer_view=[])
        with tempfile.TemporaryDirectory() as t,mock.patch.object(compat_site,'metadata',return_value=('<Safe game>','')):
            book=Path(t)
            rendered=compat_site.generate(ROOT,book,doc)
            self.assertIn('data-game-row="570"',rendered)
            self.assertIn('&lt;Safe game&gt;',rendered)
            detail=(book/'src/content/docs/community/570.md').read_text()
            self.assertIn('data-metric="ratings"',detail)
            self.assertFalse((book/'public/.limen-compat-preview').exists())
            compat_site.generate(ROOT,book,doc,preview=True)
            self.assertTrue((book/'public/.limen-compat-preview').exists())
            with self.assertRaises(ValueError):compat_site.generate(ROOT,book,{**doc,'games':[{**game,'sources':2}]})
    def test_table_values_cannot_inject_markup(self):
        output=compat_site.metric([{'game':'<script>bad</script>','worked':1}])
        self.assertNotIn('<script>',output)
        self.assertIn('<th scope="col">',output)
    def test_player_controls_and_percentages(self):
        output=compat_site.metric(compat_site.settings(dict(settings=dict(route='composed',faster_shader_preparation=True,cold_draws=['bounded',2,True,False],compute_at_load=True),worked=.8,sessions=5)))
        self.assertIn('Per-program graphics',output)
        self.assertIn('Wait briefly, then skip',output)
        self.assertIn('80%',output)
        self.assertNotIn('compute_at_load',output)

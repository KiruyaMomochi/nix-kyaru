#include <cstring>
#include <mutex>
#include <sstream>
#include <string>
#include <unordered_map>
#include <vector>
#include <utf8.h>

#include <rime_api.h>
#include <rime/algo/algebra.h>
#include <rime/common.h>
#include <rime/config.h>
#include <rime/context.h>
#include <rime/dict/reverse_lookup_dictionary.h>
#include <rime/gear/opencc.h>
#include <rime/key_event.h>
#include <rime/schema.h>
#include <rime/segmentation.h>
#include <rime/service.h>
#include <rime/ticket.h>
#include <rime/candidate.h>

namespace rime {
namespace {

struct SchemaEncoder {
  string schema_id;
  string alphabet;
  an<ReverseLookupDictionary> rev_dict;
  Projection algebra;
  bool has_algebra = false;
  an<Opencc> s2t;
};

std::mutex g_enc_mutex;
std::unordered_map<std::string, std::shared_ptr<SchemaEncoder>> g_encoders;

bool AllInAlphabet(const string& code, const string& alphabet) {
  if (code.empty())
    return false;
  if (alphabet.empty())
    return true;
  for (char c : code) {
    if (alphabet.find(c) == string::npos)
      return false;
  }
  return true;
}

std::shared_ptr<SchemaEncoder> GetOrLoadEncoder(Schema* schema) {
  if (!schema)
    return nullptr;
  const string sid = schema->schema_id();
  std::lock_guard<std::mutex> lock(g_enc_mutex);
  auto it = g_encoders.find(sid);
  if (it != g_encoders.end())
    return it->second;

  auto enc = std::make_shared<SchemaEncoder>();
  enc->schema_id = sid;
  Config* cfg = schema->config();
  if (cfg) {
    cfg->GetString("speller/alphabet", &enc->alphabet);
    if (auto list = cfg->GetList("speller/algebra")) {
      enc->has_algebra = enc->algebra.Load(list);
    }
  }
  if (auto comp = ReverseLookupDictionary::Require("reverse_lookup_dictionary")) {
    Ticket ticket(schema, "translator");
    enc->rev_dict.reset(comp->Create(ticket));
    if (enc->rev_dict && !enc->rev_dict->Load()) {
      enc->rev_dict.reset();
    }
  }
  const path s2t_path = Service::instance().deployer().shared_data_dir / "opencc" / "s2t.json";
  if (std::filesystem::exists(s2t_path)) {
    enc->s2t = New<Opencc>(s2t_path);
  }
  g_encoders[sid] = enc;
  return enc;
}

std::vector<string> LookupCharCodes(SchemaEncoder& enc, const string& ch) {
  std::vector<string> out;
  if (!enc.rev_dict)
    return out;

  string raw_syllables;
  if (!enc.rev_dict->ReverseLookup(ch, &raw_syllables) && enc.s2t) {
    string trad;
    if (enc.s2t->ConvertText(ch, &trad) && !trad.empty()) {
      enc.rev_dict->ReverseLookup(trad, &raw_syllables);
    }
  }
  if (raw_syllables.empty())
    return out;

  std::istringstream iss(raw_syllables);
  string syl;
  while (iss >> syl) {
    if (!enc.has_algebra) {
      if (AllInAlphabet(syl, enc.alphabet))
        out.push_back(syl);
      continue;
    }
    Script sc;
    sc.AddSyllable(syl);
    enc.algebra.Apply(&sc);
    string best_normal;
    string best_fallback;
    for (const auto& kv : sc) {
      if (!AllInAlphabet(kv.first, enc.alphabet))
        continue;
      for (const auto& sp : kv.second) {
        if (sp.properties.type == kNormalSpelling) {
          if (best_normal.empty() || kv.first.size() > best_normal.size())
            best_normal = kv.first;
        } else if (sp.properties.type == kFuzzySpelling) {
          if (best_fallback.empty() || kv.first.size() > best_fallback.size())
            best_fallback = kv.first;
        }
      }
    }
    const string chosen = !best_normal.empty() ? best_normal : best_fallback;
    if (!chosen.empty()) {
      bool dup = false;
      for (const auto& existing : out) {
        if (existing == chosen) {
          dup = true;
          break;
        }
      }
      if (!dup)
        out.push_back(chosen);
    }
  }
  return out;
}

}  // namespace
}  // namespace rime

extern "C" RIME_DLL bool rime_tsuzuri_encode(RimeSessionId session_id,
                                             const char* utf8_word,
                                             char* out_keys,
                                             size_t out_cap) {
  using namespace rime;
  if (!utf8_word || !out_keys || out_cap == 0)
    return false;
  out_keys[0] = '\0';

  auto session = Service::instance().GetSession(session_id);
  if (!session || !session->schema())
    return false;

  auto enc = GetOrLoadEncoder(session->schema());
  if (!enc || !enc->rev_dict)
    return false;

  std::vector<std::vector<string>> per_char;
  const char* p = utf8_word;
  const char* end = utf8_word + std::strlen(utf8_word);
  while (p < end) {
    const char* prev = p;
    try {
      utf8::next(p, end);
    } catch (...) {
      return false;
    }
    string ch(prev, p - prev);
    auto codes = LookupCharCodes(*enc, ch);
    if (codes.empty())
      return false;
    per_char.push_back(std::move(codes));
  }
  if (per_char.empty())
    return false;

  // Build up to 12 candidate key sequences across polyphonic characters.
  std::vector<string> candidates = {""};
  for (const auto& codes : per_char) {
    std::vector<string> next;
    for (const auto& prefix : candidates) {
      for (const auto& c : codes) {
        if (next.size() < 12)
          next.push_back(prefix + c);
      }
    }
    candidates = std::move(next);
  }

  string chosen = candidates[0];
  // If polyphonic choices exist, probe in a temporary session of the same schema
  // to pick the reading whose natural #1 candidate matches `utf8_word`.
  if (candidates.size() > 1) {
    SessionId probe_id = Service::instance().CreateSession();
    if (auto probe = Service::instance().GetSession(probe_id)) {
      probe->ApplySchema(new Schema(session->schema()->schema_id()));
      if (session->context() && probe->context()) {
        for (const char* opt : {"simplification", "zh_hans"}) {
          if (session->context()->get_option(opt))
            probe->context()->set_option(opt, true);
        }
      }
      for (const auto& seq : candidates) {
        probe->ClearComposition();
        for (char k : seq) {
          probe->ProcessKey(KeyEvent(static_cast<int>(static_cast<unsigned char>(k)), 0));
        }
        if (probe->context() && !probe->context()->composition().empty()) {
          if (auto cand = probe->context()->composition().back().GetSelectedCandidate()) {
            if (cand->text() == utf8_word) {
              chosen = seq;
              break;
            }
          }
        }
      }
      Service::instance().DestroySession(probe_id);
    }
  }

  if (chosen.size() + 1 > out_cap)
    return false;
  std::memcpy(out_keys, chosen.c_str(), chosen.size() + 1);
  return true;
}

//! `/api/media-providers/tts/*` (ADR-133) — the shared TTS voice picker's data
//! endpoints.
//!
//! | JS | Rust |
//! |---|---|
//! | `media-providers/tts/voices/route.js` | [`router`] `GET /tts/voices` |
//! | `media-providers/tts/deepgram/voices` | [`router`] |
//! | `media-providers/tts/elevenlabs/voices` | [`router`] |
//! | `media-providers/tts/elevenlabs/models` | [`router`] |
//! | `media-providers/tts/inworld/voices` | [`router`] |
//! | `media-providers/tts/minimax/voices` | [`router`] |
//!
//! Shapes are the source's: `{ voices, languages, byLang }` for the grouped
//! endpoints (`{ voices }` when `?lang=` is given) and `{ models, source }` for
//! the ElevenLabs model list.
//!
//! # Security note
//!
//! Every upstream call uses the API key from a **stored** connection, never one
//! from the request (the one exception is the ElevenLabs `?apiKey=` the source
//! also accepts, which is used for that call only and never persisted). Keys are
//! not echoed in any response.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{json, Map, Value};

use crate::state::AppState;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/media-providers/tts/voices", get(voices))
        .route(
            "/api/media-providers/tts/deepgram/voices",
            get(deepgram_voices),
        )
        .route(
            "/api/media-providers/tts/elevenlabs/voices",
            get(elevenlabs_voices),
        )
        .route(
            "/api/media-providers/tts/elevenlabs/models",
            get(elevenlabs_models),
        )
        .route(
            "/api/media-providers/tts/inworld/voices",
            get(inworld_voices),
        )
        .route(
            "/api/media-providers/tts/minimax/voices",
            get(minimax_voices),
        )
}

fn err_json(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

/// The first active connection's API key for `provider`.
fn api_key_for(state: &AppState, provider: &str) -> Option<String> {
    let conns = db_repos::connections::get_provider_connections(
        &state.db,
        &db_repos::connections::ConnFilter {
            provider: Some(provider),
            is_active: Some(true),
        },
    )
    .ok()?;
    conns
        .iter()
        .find_map(|c| c.get("apiKey").and_then(Value::as_str).map(String::from))
        .filter(|k| !k.is_empty())
}

/// `new Intl.DisplayNames(["en"], { type: "language" }).of(code)`, with the
/// code echoed when ICU has no name (`ttsVoices.js:4-11`). Generated from the
/// same ICU the source's Node runtime uses; codes ICU leaves unknown fall back
/// to themselves.
fn lang_name(code: &str) -> String {
    let name = match code {
        "aa" => "Afar",
        "ab" => "Abkhazian",
        "ae" => "Avestan",
        "af" => "Afrikaans",
        "ak" => "Akan",
        "am" => "Amharic",
        "an" => "Aragonese",
        "ar" => "Arabic",
        "as" => "Assamese",
        "av" => "Avaric",
        "ay" => "Aymara",
        "az" => "Azerbaijani",
        "ba" => "Bashkir",
        "be" => "Belarusian",
        "bg" => "Bulgarian",
        "bh" => "Bhojpuri",
        "bi" => "Bislama",
        "bm" => "Bambara",
        "bn" => "Bangla",
        "bo" => "Tibetan",
        "br" => "Breton",
        "bs" => "Bosnian",
        "ca" => "Catalan",
        "ce" => "Chechen",
        "ch" => "Chamorro",
        "co" => "Corsican",
        "cr" => "Cree",
        "cs" => "Czech",
        "cu" => "Church Slavic",
        "cv" => "Chuvash",
        "cy" => "Welsh",
        "da" => "Danish",
        "de" => "German",
        "dv" => "Divehi",
        "dz" => "Dzongkha",
        "ee" => "Ewe",
        "el" => "Greek",
        "en" => "English",
        "eo" => "Esperanto",
        "es" => "Spanish",
        "et" => "Estonian",
        "eu" => "Basque",
        "fa" => "Persian",
        "ff" => "Fula",
        "fi" => "Finnish",
        "fj" => "Fijian",
        "fo" => "Faroese",
        "fr" => "French",
        "fy" => "Western Frisian",
        "ga" => "Irish",
        "gd" => "Scottish Gaelic",
        "gl" => "Galician",
        "gn" => "Guarani",
        "gu" => "Gujarati",
        "gv" => "Manx",
        "ha" => "Hausa",
        "he" => "Hebrew",
        "hi" => "Hindi",
        "ho" => "Hiri Motu",
        "hr" => "Croatian",
        "ht" => "Haitian Creole",
        "hu" => "Hungarian",
        "hy" => "Armenian",
        "hz" => "Herero",
        "ia" => "Interlingua",
        "id" => "Indonesian",
        "ie" => "Interlingue",
        "ig" => "Igbo",
        "ii" => "Sichuan Yi",
        "ik" => "Inupiaq",
        "io" => "Ido",
        "is" => "Icelandic",
        "it" => "Italian",
        "iu" => "Inuktitut",
        "ja" => "Japanese",
        "jv" => "Javanese",
        "ka" => "Georgian",
        "kg" => "Kongo",
        "ki" => "Kikuyu",
        "kj" => "Kuanyama",
        "kk" => "Kazakh",
        "kl" => "Kalaallisut",
        "km" => "Khmer",
        "kn" => "Kannada",
        "ko" => "Korean",
        "kr" => "Kanuri",
        "ks" => "Kashmiri",
        "ku" => "Kurdish",
        "kv" => "Komi",
        "kw" => "Cornish",
        "ky" => "Kyrgyz",
        "la" => "Latin",
        "lb" => "Luxembourgish",
        "lg" => "Ganda",
        "li" => "Limburgish",
        "ln" => "Lingala",
        "lo" => "Lao",
        "lt" => "Lithuanian",
        "lu" => "Luba-Katanga",
        "lv" => "Latvian",
        "mg" => "Malagasy",
        "mh" => "Marshallese",
        "mi" => "Māori",
        "mk" => "Macedonian",
        "ml" => "Malayalam",
        "mn" => "Mongolian",
        "mr" => "Marathi",
        "ms" => "Malay",
        "mt" => "Maltese",
        "my" => "Burmese",
        "na" => "Nauru",
        "nb" => "Norwegian Bokmål",
        "nd" => "North Ndebele",
        "ne" => "Nepali",
        "ng" => "Ndonga",
        "nl" => "Dutch",
        "nn" => "Norwegian Nynorsk",
        "no" => "Norwegian",
        "nr" => "South Ndebele",
        "nv" => "Navajo",
        "ny" => "Nyanja",
        "oc" => "Occitan",
        "oj" => "Ojibwa",
        "om" => "Oromo",
        "or" => "Odia",
        "os" => "Ossetic",
        "pa" => "Punjabi",
        "pi" => "Pali",
        "pl" => "Polish",
        "ps" => "Pashto",
        "pt" => "Portuguese",
        "qu" => "Quechua",
        "rm" => "Romansh",
        "rn" => "Rundi",
        "ro" => "Romanian",
        "ru" => "Russian",
        "rw" => "Kinyarwanda",
        "sa" => "Sanskrit",
        "sc" => "Sardinian",
        "sd" => "Sindhi",
        "se" => "Northern Sami",
        "sg" => "Sango",
        "si" => "Sinhala",
        "sk" => "Slovak",
        "sl" => "Slovenian",
        "sm" => "Samoan",
        "sn" => "Shona",
        "so" => "Somali",
        "sq" => "Albanian",
        "sr" => "Serbian",
        "ss" => "Swati",
        "st" => "Southern Sotho",
        "su" => "Sundanese",
        "sv" => "Swedish",
        "sw" => "Swahili",
        "ta" => "Tamil",
        "te" => "Telugu",
        "tg" => "Tajik",
        "th" => "Thai",
        "ti" => "Tigrinya",
        "tk" => "Turkmen",
        "tl" => "Filipino",
        "tn" => "Tswana",
        "to" => "Tongan",
        "tr" => "Turkish",
        "ts" => "Tsonga",
        "tt" => "Tatar",
        "tw" => "Akan",
        "ty" => "Tahitian",
        "ug" => "Uyghur",
        "uk" => "Ukrainian",
        "ur" => "Urdu",
        "uz" => "Uzbek",
        "ve" => "Venda",
        "vi" => "Vietnamese",
        "vo" => "Volapük",
        "wa" => "Walloon",
        "wo" => "Wolof",
        "xh" => "Xhosa",
        "yi" => "Yiddish",
        "yo" => "Yoruba",
        "za" => "Zhuang",
        "zh" => "Chinese",
        "zu" => "Zulu",
        // Alt codes `Intl.DisplayNames` resolves; the tables only spell the
        // canonical form.
        "in" => "Indonesian",
        "iw" => "Hebrew",
        "ji" => "Yiddish",
        "jw" => "Javanese",
        "mo" => "Romanian",
        "sh" => "Serbian (Latin)",
        _ => code,
    };
    name.to_string()
}

/// Base letter for the primary collation strength: `Intl.Collator` treats
/// diacritics as insignificant, so `Māori` keys as `maori`, `Åland` as `aland`.
fn fold_char(c: char) -> char {
    match c {
        'À' | 'Á' | 'Â' | 'Ã' | 'Ä' | 'Å' | 'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'Ā' | 'ā' | 'Ă'
        | 'ă' | 'Ą' | 'ą' => 'a',
        'Ç' | 'ç' | 'Ć' | 'ć' | 'Ĉ' | 'ĉ' | 'Ċ' | 'ċ' | 'Č' | 'č' => 'c',
        'Ď' | 'ď' => 'd',
        'È' | 'É' | 'Ê' | 'Ë' | 'è' | 'é' | 'ê' | 'ë' | 'Ē' | 'ē' | 'Ĕ' | 'ĕ' | 'Ė' | 'ė' | 'Ę'
        | 'ę' | 'Ě' | 'ě' => 'e',
        'Ĝ' | 'ĝ' | 'Ğ' | 'ğ' | 'Ġ' | 'ġ' | 'Ģ' | 'ģ' => 'g',
        'Ĥ' | 'ĥ' => 'h',
        'Ì' | 'Í' | 'Î' | 'Ï' | 'ì' | 'í' | 'î' | 'ï' | 'Ĩ' | 'ĩ' | 'Ī' | 'ī' | 'Ĭ' | 'ĭ' | 'Į'
        | 'į' | 'İ' => 'i',
        'Ĵ' | 'ĵ' => 'j',
        'Ķ' | 'ķ' => 'k',
        'Ĺ' | 'ĺ' | 'Ļ' | 'ļ' | 'Ľ' | 'ľ' => 'l',
        'Ñ' | 'ñ' | 'Ń' | 'ń' | 'Ņ' | 'ņ' | 'Ň' | 'ň' => 'n',
        'Ò' | 'Ó' | 'Ô' | 'Õ' | 'Ö' | 'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'Ō' | 'ō' | 'Ŏ' | 'ŏ' | 'Ő'
        | 'ő' => 'o',
        'Ŕ' | 'ŕ' | 'Ŗ' | 'ŗ' | 'Ř' | 'ř' => 'r',
        'Ś' | 'ś' | 'Ŝ' | 'ŝ' | 'Ş' | 'ş' | 'Š' | 'š' => 's',
        'Ţ' | 'ţ' | 'Ť' | 'ť' => 't',
        'Ù' | 'Ú' | 'Û' | 'Ü' | 'ù' | 'ú' | 'û' | 'ü' | 'Ũ' | 'ũ' | 'Ū' | 'ū' | 'Ŭ' | 'ŭ' | 'Ů'
        | 'ů' | 'Ű' | 'ű' | 'Ų' | 'ų' => 'u',
        'Ŵ' | 'ŵ' => 'w',
        'Ý' | 'ý' | 'ÿ' | 'Ŷ' | 'ŷ' | 'Ÿ' => 'y',
        'Ź' | 'ź' | 'Ż' | 'ż' | 'Ž' | 'ž' => 'z',
        other => other,
    }
}

/// `a.name.localeCompare(b.name)` — the ordering the oracle applies to the
/// voice lists (`ttsVoices.js` sorted list, MiniMax `normalizeMiniMaxVoices`).
/// Case- and diacritic-insensitive, punctuation below letters.
fn locale_compare(a: &str, b: &str) -> std::cmp::Ordering {
    fn key(s: &str) -> Vec<(u8, char)> {
        s.chars()
            .map(|c| {
                let folded = fold_char(c.to_lowercase().next().unwrap_or(c));
                (u8::from(folded.is_alphanumeric()), folded)
            })
            .collect()
    }
    key(a).cmp(&key(b))
}

/// `new Intl.DisplayNames(["en"], { type: "region" }).of(code)` — the
/// `countryName` field `ttsVoices.js:9` stamps on edge/local voices.
fn country_name(code: &str) -> String {
    if code.is_empty() {
        return String::new();
    }
    let name = match code.to_ascii_uppercase().as_str() {
        "AD" => "Andorra",
        "AE" => "United Arab Emirates",
        "AF" => "Afghanistan",
        "AG" => "Antigua & Barbuda",
        "AI" => "Anguilla",
        "AL" => "Albania",
        "AM" => "Armenia",
        "AO" => "Angola",
        "AQ" => "Antarctica",
        "AR" => "Argentina",
        "AS" => "American Samoa",
        "AT" => "Austria",
        "AU" => "Australia",
        "AW" => "Aruba",
        "AX" => "Åland Islands",
        "AZ" => "Azerbaijan",
        "BA" => "Bosnia & Herzegovina",
        "BB" => "Barbados",
        "BD" => "Bangladesh",
        "BE" => "Belgium",
        "BF" => "Burkina Faso",
        "BG" => "Bulgaria",
        "BH" => "Bahrain",
        "BI" => "Burundi",
        "BJ" => "Benin",
        "BL" => "St. Barthélemy",
        "BM" => "Bermuda",
        "BN" => "Brunei",
        "BO" => "Bolivia",
        "BQ" => "Caribbean Netherlands",
        "BR" => "Brazil",
        "BS" => "Bahamas",
        "BT" => "Bhutan",
        "BV" => "Bouvet Island",
        "BW" => "Botswana",
        "BY" => "Belarus",
        "BZ" => "Belize",
        "CA" => "Canada",
        "CC" => "Cocos (Keeling) Islands",
        "CD" => "Congo - Kinshasa",
        "CF" => "Central African Republic",
        "CG" => "Congo - Brazzaville",
        "CH" => "Switzerland",
        "CI" => "Côte d’Ivoire",
        "CK" => "Cook Islands",
        "CL" => "Chile",
        "CM" => "Cameroon",
        "CN" => "China",
        "CO" => "Colombia",
        "CR" => "Costa Rica",
        "CU" => "Cuba",
        "CV" => "Cape Verde",
        "CW" => "Curaçao",
        "CX" => "Christmas Island",
        "CY" => "Cyprus",
        "CZ" => "Czechia",
        "DE" => "Germany",
        "DJ" => "Djibouti",
        "DK" => "Denmark",
        "DM" => "Dominica",
        "DO" => "Dominican Republic",
        "DZ" => "Algeria",
        "EC" => "Ecuador",
        "EE" => "Estonia",
        "EG" => "Egypt",
        "EH" => "Western Sahara",
        "ER" => "Eritrea",
        "ES" => "Spain",
        "ET" => "Ethiopia",
        "FI" => "Finland",
        "FJ" => "Fiji",
        "FK" => "Falkland Islands",
        "FM" => "Micronesia",
        "FO" => "Faroe Islands",
        "FR" => "France",
        "GA" => "Gabon",
        "GB" => "United Kingdom",
        "GD" => "Grenada",
        "GE" => "Georgia",
        "GF" => "French Guiana",
        "GG" => "Guernsey",
        "GH" => "Ghana",
        "GI" => "Gibraltar",
        "GL" => "Greenland",
        "GM" => "Gambia",
        "GN" => "Guinea",
        "GP" => "Guadeloupe",
        "GQ" => "Equatorial Guinea",
        "GR" => "Greece",
        "GS" => "South Georgia & South Sandwich Islands",
        "GT" => "Guatemala",
        "GU" => "Guam",
        "GW" => "Guinea-Bissau",
        "GY" => "Guyana",
        "HK" => "Hong Kong SAR China",
        "HM" => "Heard & McDonald Islands",
        "HN" => "Honduras",
        "HR" => "Croatia",
        "HT" => "Haiti",
        "HU" => "Hungary",
        "ID" => "Indonesia",
        "IE" => "Ireland",
        "IL" => "Israel",
        "IM" => "Isle of Man",
        "IN" => "India",
        "IO" => "British Indian Ocean Territory",
        "IQ" => "Iraq",
        "IR" => "Iran",
        "IS" => "Iceland",
        "IT" => "Italy",
        "JE" => "Jersey",
        "JM" => "Jamaica",
        "JO" => "Jordan",
        "JP" => "Japan",
        "KE" => "Kenya",
        "KG" => "Kyrgyzstan",
        "KH" => "Cambodia",
        "KI" => "Kiribati",
        "KM" => "Comoros",
        "KN" => "St. Kitts & Nevis",
        "KP" => "North Korea",
        "KR" => "South Korea",
        "KW" => "Kuwait",
        "KY" => "Cayman Islands",
        "KZ" => "Kazakhstan",
        "LA" => "Laos",
        "LB" => "Lebanon",
        "LC" => "St. Lucia",
        "LI" => "Liechtenstein",
        "LK" => "Sri Lanka",
        "LR" => "Liberia",
        "LS" => "Lesotho",
        "LT" => "Lithuania",
        "LU" => "Luxembourg",
        "LV" => "Latvia",
        "LY" => "Libya",
        "MA" => "Morocco",
        "MC" => "Monaco",
        "MD" => "Moldova",
        "ME" => "Montenegro",
        "MF" => "St. Martin",
        "MG" => "Madagascar",
        "MH" => "Marshall Islands",
        "MK" => "North Macedonia",
        "ML" => "Mali",
        "MM" => "Myanmar (Burma)",
        "MN" => "Mongolia",
        "MO" => "Macao SAR China",
        "MP" => "Northern Mariana Islands",
        "MQ" => "Martinique",
        "MR" => "Mauritania",
        "MS" => "Montserrat",
        "MT" => "Malta",
        "MU" => "Mauritius",
        "MV" => "Maldives",
        "MW" => "Malawi",
        "MX" => "Mexico",
        "MY" => "Malaysia",
        "MZ" => "Mozambique",
        "NA" => "Namibia",
        "NC" => "New Caledonia",
        "NE" => "Niger",
        "NF" => "Norfolk Island",
        "NG" => "Nigeria",
        "NI" => "Nicaragua",
        "NL" => "Netherlands",
        "NO" => "Norway",
        "NP" => "Nepal",
        "NR" => "Nauru",
        "NU" => "Niue",
        "NZ" => "New Zealand",
        "OM" => "Oman",
        "PA" => "Panama",
        "PE" => "Peru",
        "PF" => "French Polynesia",
        "PG" => "Papua New Guinea",
        "PH" => "Philippines",
        "PK" => "Pakistan",
        "PL" => "Poland",
        "PM" => "St. Pierre & Miquelon",
        "PN" => "Pitcairn Islands",
        "PR" => "Puerto Rico",
        "PS" => "Palestinian Territories",
        "PT" => "Portugal",
        "PW" => "Palau",
        "PY" => "Paraguay",
        "QA" => "Qatar",
        "RE" => "Réunion",
        "RO" => "Romania",
        "RS" => "Serbia",
        "RU" => "Russia",
        "RW" => "Rwanda",
        "SA" => "Saudi Arabia",
        "SB" => "Solomon Islands",
        "SC" => "Seychelles",
        "SD" => "Sudan",
        "SE" => "Sweden",
        "SG" => "Singapore",
        "SH" => "St. Helena",
        "SI" => "Slovenia",
        "SJ" => "Svalbard & Jan Mayen",
        "SK" => "Slovakia",
        "SL" => "Sierra Leone",
        "SM" => "San Marino",
        "SN" => "Senegal",
        "SO" => "Somalia",
        "SR" => "Suriname",
        "SS" => "South Sudan",
        "ST" => "São Tomé & Príncipe",
        "SV" => "El Salvador",
        "SX" => "Sint Maarten",
        "SY" => "Syria",
        "SZ" => "Eswatini",
        "TC" => "Turks & Caicos Islands",
        "TD" => "Chad",
        "TF" => "French Southern Territories",
        "TG" => "Togo",
        "TH" => "Thailand",
        "TJ" => "Tajikistan",
        "TK" => "Tokelau",
        "TL" => "Timor-Leste",
        "TM" => "Turkmenistan",
        "TN" => "Tunisia",
        "TO" => "Tonga",
        "TR" => "Türkiye",
        "TT" => "Trinidad & Tobago",
        "TV" => "Tuvalu",
        "TW" => "Taiwan",
        "TZ" => "Tanzania",
        "UA" => "Ukraine",
        "UG" => "Uganda",
        "UM" => "U.S. Outlying Islands",
        "US" => "United States",
        "UY" => "Uruguay",
        "UZ" => "Uzbekistan",
        "VA" => "Vatican City",
        "VC" => "St. Vincent & Grenadines",
        "VE" => "Venezuela",
        "VG" => "British Virgin Islands",
        "VI" => "U.S. Virgin Islands",
        "VN" => "Vietnam",
        "VU" => "Vanuatu",
        "WF" => "Wallis & Futuna",
        "WS" => "Samoa",
        "YE" => "Yemen",
        "YT" => "Mayotte",
        "AC" => "Ascension Island",
        "AN" => "Curaçao",
        "BU" => "Myanmar (Burma)",
        "CP" => "Clipperton Island",
        "CQ" => "Sark",
        "CS" => "Serbia",
        "DD" => "Germany",
        "DG" => "Diego Garcia",
        "DY" => "Benin",
        "EA" => "Ceuta & Melilla",
        "EU" => "European Union",
        "EZ" => "Eurozone",
        "FX" => "France",
        "HV" => "Burkina Faso",
        "IC" => "Canary Islands",
        "NH" => "Vanuatu",
        "QO" => "Outlying Oceania",
        "RH" => "Zimbabwe",
        "SU" => "Russia",
        "TA" => "Tristan da Cunha",
        "TP" => "Timor-Leste",
        "UK" => "United Kingdom",
        "UN" => "United Nations",
        "VD" => "Vietnam",
        "XA" => "Pseudo-Accents",
        "XB" => "Pseudo-Bidi",
        "XK" => "Kosovo",
        "YD" => "Yemen",
        "YU" => "Serbia",
        "ZR" => "Congo - Kinshasa",
        "ZZ" => "Unknown Region",
        "ZA" => "South Africa",
        "ZM" => "Zambia",
        "ZW" => "Zimbabwe",
        _ => code,
    };
    name.to_string()
}

/// Group voices by their `lang` and sort the language list by display name.
///
/// The shared endpoint (`ttsVoices.js:63-75`) answers `{ voices, languages, byLang }`;
/// the per-provider routes (`deepgram/voices/route.js:60-64` and siblings) answer
/// only `{ languages, byLang }`, and every one of them answers `{ voices }` for a
/// `?lang=` filter. `with_voices` selects the first shape.
fn group_by_lang(voices: Vec<Value>, lang_filter: Option<&str>, with_voices: bool) -> Value {
    if let Some(lang) = lang_filter {
        let filtered: Vec<Value> = voices
            .into_iter()
            .filter(|v| v.get("lang").and_then(Value::as_str) == Some(lang))
            .collect();
        return json!({ "voices": filtered });
    }
    let mut by_lang: Map<String, Value> = Map::new();
    for voice in &voices {
        let Some(lang) = voice.get("lang").and_then(Value::as_str) else {
            continue;
        };
        let entry = by_lang
            .entry(lang.to_string())
            .or_insert_with(|| json!({ "code": lang, "name": lang_name(lang), "voices": [] }));
        if let Some(list) = entry.get_mut("voices").and_then(Value::as_array_mut) {
            list.push(voice.clone());
        }
    }
    let mut languages: Vec<Value> = by_lang.values().cloned().collect();
    languages.sort_by(|a, b| {
        locale_compare(
            a.get("name").and_then(Value::as_str).unwrap_or(""),
            b.get("name").and_then(Value::as_str).unwrap_or(""),
        )
    });
    if with_voices {
        json!({ "voices": voices, "languages": languages, "byLang": Value::Object(by_lang) })
    } else {
        json!({ "languages": languages, "byLang": Value::Object(by_lang) })
    }
}

#[derive(serde::Deserialize, Default)]
struct VoicesQuery {
    provider: Option<String>,
    lang: Option<String>,
    #[serde(rename = "apiKey")]
    api_key: Option<String>,
    #[serde(rename = "voice_type")]
    voice_type: Option<String>,
}

/// The shared voice-listing entry the `/v1/audio/voices` route reuses.
pub async fn list_voices(
    state: &AppState,
    provider: &str,
    lang: Option<&str>,
) -> Result<Value, String> {
    match provider {
        "edge-tts" => Ok(group_by_lang(
            normalize_edge(fetch_edge_tts(&state.http).await?),
            lang,
            true,
        )),
        "local-device" => Ok(group_by_lang(
            normalize_local(local_device_voices()),
            lang,
            true,
        )),
        // `ttsVoices.js:32` takes the `useElevenShape` branch for gemini too:
        // the prebuilt fetcher list (`gemini.js:95-105`) is remapped to the
        // elevenlabs voice shape before grouping.
        "gemini" => Ok(group_by_lang(normalize_gemini(gemini_voices()), lang, true)),
        "elevenlabs" => {
            let key = api_key_for(state, "elevenlabs").ok_or("ElevenLabs API key required")?;
            Ok(group_by_lang(
                normalize_eleven(fetch_elevenlabs(&state.http, &key).await?),
                lang,
                true,
            ))
        }
        "deepgram" => Ok(group_by_lang(
            fetch_deepgram_voices(state)
                .await?
                .as_array()
                .cloned()
                .unwrap_or_default(),
            lang,
            true,
        )),
        "inworld" => Ok(group_by_lang(
            fetch_inworld_voices(state)
                .await?
                .as_array()
                .cloned()
                .unwrap_or_default(),
            lang,
            true,
        )),
        other => Err(format!("Provider '{other}' does not support voice listing")),
    }
}

/// The three dedicated voice routes' contract as `(status, body)`, so
/// `/v1/audio/voices` can relay it the way the source does through a self-fetch
/// (`src/app/api/v1/audio/voices/route.js:29-40`).
pub async fn voices_api(state: &Arc<AppState>, provider: &str, lang: Option<&str>) -> (u16, Value) {
    let lang = lang.filter(|l| !l.is_empty());
    match provider {
        "elevenlabs" => {
            let Some(key) = api_key_for(state, "elevenlabs") else {
                return (400, json!({ "error": "No ElevenLabs connection found" }));
            };
            match fetch_elevenlabs(&state.http, &key).await {
                Ok(raw) => (
                    200,
                    group_by_eleven_langs(raw, lang)
                        .as_object()
                        .cloned()
                        .map(Value::Object)
                        .unwrap_or(json!({})),
                ),
                Err(e) => (502, json!({ "error": e })),
            }
        }
        "deepgram" => {
            if api_key_for(state, "deepgram").is_none() {
                return (400, json!({ "error": "No Deepgram connection found" }));
            }
            match fetch_deepgram_voices(state).await {
                Ok(voices) => (
                    200,
                    group_by_lang(voices.as_array().cloned().unwrap_or_default(), lang, false),
                ),
                Err(msg) => (502, json!({ "error": msg })),
            }
        }
        "inworld" => {
            if api_key_for(state, "inworld").is_none() {
                return (400, json!({ "error": "No Inworld connection found" }));
            }
            match fetch_inworld_voices(state).await {
                Ok(voices) => (
                    200,
                    group_by_lang(voices.as_array().cloned().unwrap_or_default(), lang, false),
                ),
                Err(msg) => (502, json!({ "error": msg })),
            }
        }
        _ => (
            404,
            json!({ "error": format!("no internal route for {provider}") }),
        ),
    }
}

async fn voices(State(state): State<Arc<AppState>>, Query(q): Query<VoicesQuery>) -> Response {
    let provider = q.provider.clone().unwrap_or_else(|| "edge-tts".into());
    let lang = q.lang.as_deref().filter(|l| !l.is_empty());
    // `listTtsVoices` answers `{error}` for an unknown provider — the route maps
    // that to 400 — and throws for every other failure, which its `catch` turns
    // into a 502 (`media-providers/tts/voices/route.js:13-17`).
    match provider.as_str() {
        "edge-tts" => match fetch_edge_tts(&state.http).await {
            Ok(raw) => Json(group_by_lang(normalize_edge(raw), lang, true)).into_response(),
            Err(e) => err_json(StatusCode::BAD_GATEWAY, &e),
        },
        "local-device" => Json(group_by_lang(
            normalize_local(crate::routes::media::local_device_voices()),
            lang,
            true,
        ))
        .into_response(),
        // `VOICE_FETCHERS.gemini` yields the prebuilt list and takes the
        // ElevenLabs shape (`ttsVoices.js:36-49`).
        "gemini" => {
            Json(group_by_lang(normalize_gemini(gemini_voices()), lang, true)).into_response()
        }
        "elevenlabs" => {
            // `listTtsVoices(provider, lang, searchParams.get("apiKey"))` — the
            // shared route takes the key from the query, never from the DB
            // (`media-providers/tts/voices/route.js:11`).
            let Some(key) = q.api_key.clone().filter(|k| !k.is_empty()) else {
                return err_json(StatusCode::BAD_GATEWAY, "ElevenLabs API key required");
            };
            match fetch_elevenlabs(&state.http, &key).await {
                Ok(raw) => Json(group_by_lang(normalize_eleven(raw), lang, true)).into_response(),
                Err(e) => err_json(StatusCode::BAD_GATEWAY, &e),
            }
        }
        other => err_json(
            StatusCode::BAD_REQUEST,
            &format!("Provider '{other}' does not support voice listing"),
        ),
    }
}

/// The source caches every voice list: edge-tts and ElevenLabs for 24 h
/// (`edgeTts.js:7`, `elevenlabs.js:4`), local-device for the life of the process
/// (`localDevice.js:10`). A fresh process starts empty, same as these modules.
const VOICES_TTL: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

type Cache = Mutex<HashMap<String, (Instant, Value)>>;

fn cache_slot() -> &'static Cache {
    static CACHE: OnceLock<Cache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cache_get(key: &str, ttl: std::time::Duration) -> Option<Value> {
    let cache = cache_slot().lock().ok()?;
    let (time, value) = cache.get(key)?;
    (time.elapsed() < ttl).then(|| value.clone())
}

fn cache_put(key: &str, value: &Value) {
    if let Ok(mut cache) = cache_slot().lock() {
        cache.insert(key.to_string(), (Instant::now(), value.clone()));
    }
}

async fn fetch_edge_tts(client: &reqwest::Client) -> Result<Value, String> {
    if let Some(cached) = cache_get("edge-tts", VOICES_TTL) {
        return Ok(cached);
    }
    let res = client
        .get("https://speech.platform.bing.com/consumer/speech/synthesize/readaloud/voices/list?trustedclienttoken=6A5AA1D4EAFF4E9FB37E23D68491D6F4")
        .timeout(std::time::Duration::from_secs(20))
        .header("User-Agent", "Mozilla/5.0")
        .send()
        .await
        .map_err(|e| format!("Edge TTS voices fetch failed: {e}"))?;
    if !res.status().is_success() {
        return Err(format!(
            "Edge TTS voices fetch failed: {}",
            res.status().as_u16()
        ));
    }
    let data: Value = res.json().await.map_err(|e| e.to_string())?;
    cache_put("edge-tts", &data);
    Ok(data)
}

/// `fetchGeminiVoices()` — Gemini has no list API, so the adapter ships the
/// prebuilt set (`gemini.js:95-108`) shaped like ElevenLabs voices
/// (`{voice_id, name, labels:{language,gender}}`) so `normalize_eleven` groups it.
fn gemini_voices() -> Vec<Value> {
    const PREBUILT: &[(&str, &str, &str)] = &[
        ("Zephyr", "en", "Female"),
        ("Puck", "en", "Male"),
        ("Charon", "en", "Male"),
        ("Kore", "en", "Female"),
        ("Fenrir", "en", "Male"),
        ("Leda", "en", "Female"),
        ("Orus", "en", "Male"),
        ("Aoede", "en", "Female"),
        ("Callirrhoe", "en", "Female"),
        ("Autonoe", "en", "Female"),
        ("Enceladus", "en", "Male"),
        ("Iapetus", "en", "Male"),
        ("Umbriel", "en", "Male"),
        ("Algieba", "en", "Male"),
        ("Despina", "en", "Female"),
        ("Erinome", "en", "Female"),
        ("Algenib", "en", "Male"),
        ("Rasalgethi", "en", "Male"),
        ("Laomedeia", "en", "Female"),
        ("Achernar", "en", "Female"),
        ("Alnilam", "en", "Male"),
        ("Schedar", "en", "Male"),
        ("Gacrux", "en", "Female"),
        ("Pulcherrima", "en", "Female"),
        ("Achird", "en", "Male"),
        ("Zubenelgenubi", "en", "Male"),
        ("Vindemiatrix", "en", "Female"),
        ("Sadachbia", "en", "Male"),
        ("Sadaltager", "en", "Male"),
        ("Sulafat", "en", "Female"),
    ];
    PREBUILT
        .iter()
        .map(|(id, lang, gender)| {
            json!({ "voice_id": id, "name": id, "labels": { "language": lang, "gender": gender } })
        })
        .collect()
}

fn normalize_edge(raw: Value) -> Vec<Value> {
    raw.as_array()
        .map(|list| {
            list.iter()
                .map(|v| {
                    let locale = v.get("Locale").and_then(Value::as_str).unwrap_or("");
                    let parts: Vec<&str> = locale.split('-').collect();
                    let lang = parts.first().copied().unwrap_or("");
                    let country = parts.get(1).copied().unwrap_or("");
                    let short = v.get("ShortName").and_then(Value::as_str).unwrap_or("");
                    let friendly = v
                        .get("FriendlyName")
                        .and_then(Value::as_str)
                        .unwrap_or(short)
                        .trim_start_matches("Microsoft ")
                        .replace(" Online (Natural) - ", " (");
                    json!({
                        "id": short,
                        "name": friendly,
                        "locale": locale,
                        "lang": lang,
                        "country": country,
                        "countryName": country_name(if country.is_empty() { lang } else { country }),
                        "langName": lang_name(lang),
                        "gender": v.get("Gender").cloned().unwrap_or(json!("")),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// `fetchLocalDeviceVoices()` (`localDevice.js:24-60`): macOS `say -v ?` or
/// Windows SAPI, whichever the platform is, cached after the first read; any
/// failure is caught and answered with `[]` rather than an error.
pub fn local_device_voices() -> Value {
    let voices = if cfg!(target_os = "windows") {
        local_voices_windows()
    } else {
        local_voices_mac()
    };
    Value::Array(voices.unwrap_or_default())
}

/// `fetchVoicesMac()`: each line is `<name>` TAB `<locale># <comment>`, where the
/// locale follows a run of two or more spaces and is `xx_YY`
/// (`/^([^\s].*?)\s{2,}([a-z]{2}_[A-Z]{2})/`).
fn local_voices_mac() -> Option<Vec<Value>> {
    let out = std::process::Command::new("say")
        .arg("-v")
        .arg("?")
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let mut list = Vec::new();
    for line in text.lines() {
        let Some((name, rest)) = split_field(line) else {
            continue;
        };
        let Some((locale, _)) = split_field(rest) else {
            continue;
        };
        let mut parts = locale.split('_');
        let (Some(lang), Some(country)) = (parts.next(), parts.next()) else {
            continue;
        };
        if lang.len() != 2 || country.len() != 2 {
            continue;
        }
        if !lang.bytes().all(|b| b.is_ascii_lowercase())
            || !country.bytes().all(|b| b.is_ascii_uppercase())
        {
            continue;
        }
        let name = name.trim();
        list.push(json!({
            "id": name,
            "name": name,
            "locale": locale,
            "lang": lang,
            "country": country,
            "gender": "",
        }));
    }
    Some(list)
}

/// The regex's field split: text up to the first run of two or more spaces,
/// then the remainder with that run removed.
fn split_field(line: &str) -> Option<(&str, &str)> {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] == b' ' && bytes[i + 1] == b' ' {
            let mut j = i;
            while j < bytes.len() && bytes[j] == b' ' {
                j += 1;
            }
            return Some((&line[..i], &line[j..]));
        }
        i += 1;
    }
    None
}

/// `fetchVoicesWin()`: SAPI `GetInstalledVoices()` piped through `ConvertTo-Json`.
fn local_voices_windows() -> Option<Vec<Value>> {
    let script = concat!(
        "Add-Type -AssemblyName System.Speech; ",
        "$s = New-Object System.Speech.Synthesis.SpeechSynthesizer; ",
        "$s.GetInstalledVoices() | ForEach-Object { $v = $_.VoiceInfo; ",
        "[PSCustomObject]@{ Name=$v.Name; Culture=$v.Culture.Name; Gender=$v.Gender } } ",
        "| ConvertTo-Json -Compress"
    );
    let out = std::process::Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            script,
        ])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let raw: Value = serde_json::from_str(text.trim()).ok()?;
    let list: Vec<Value> = match raw {
        Value::Array(list) => list,
        other => vec![other],
    };
    let mut voices = Vec::new();
    for v in list {
        let culture = v.get("Culture").and_then(Value::as_str).unwrap_or("en-US");
        let mut parts = culture.splitn(2, '-');
        let lang = parts.next().unwrap_or("en");
        let country = parts.next().unwrap_or("");
        let gender = match v.get("Gender") {
            Some(Value::Number(n)) if n.as_i64() == Some(1) => "Male",
            Some(Value::Number(n)) if n.as_i64() == Some(2) => "Female",
            Some(Value::String(s)) if s == "Male" => "Male",
            Some(Value::String(s)) if s == "Female" => "Female",
            _ => "",
        };
        let name = v.get("Name").cloned().unwrap_or(Value::Null);
        voices.push(json!({
            "id": name,
            "name": name,
            "locale": culture.replace('-', "_"),
            "lang": lang,
            "country": country,
            "gender": gender,
        }));
    }
    Some(voices)
}

fn normalize_local(raw: Value) -> Vec<Value> {
    raw.as_array()
        .map(|list| {
            list.iter()
                .map(|v| {
                    let lang = v.get("lang").and_then(Value::as_str).unwrap_or("");
                    let country = v.get("country").and_then(Value::as_str).unwrap_or("");
                    json!({
                        "id": v.get("id").cloned().unwrap_or(Value::Null),
                        "name": v.get("name").cloned().unwrap_or(Value::Null),
                        "locale": v.get("locale").and_then(Value::as_str).unwrap_or("").replace('_', "-"),
                        "lang": lang,
                        "country": country,
                        "countryName": country_name(country),
                        "langName": lang_name(lang),
                        "gender": v.get("gender").cloned().unwrap_or(json!("")),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

async fn fetch_elevenlabs(client: &reqwest::Client, key: &str) -> Result<Value, String> {
    // Cached by API key (`elevenlabs.js:6-10`).
    let cache_key = format!("elevenlabs:{key}");
    if let Some(cached) = cache_get(&cache_key, VOICES_TTL) {
        return Ok(cached);
    }
    let res = client
        .get("https://api.elevenlabs.io/v1/voices")
        .timeout(std::time::Duration::from_secs(20))
        .header("xi-api-key", key)
        .send()
        .await
        .map_err(|e| format!("ElevenLabs voices fetch failed: {e}"))?;
    if !res.status().is_success() {
        return Err(format!(
            "ElevenLabs voices fetch failed: {}",
            res.status().as_u16()
        ));
    }
    let data: Value = res.json().await.map_err(|e| e.to_string())?;
    cache_put(&cache_key, &data);
    Ok(data)
}

/// `ttsVoices.js:32-45` — the `useElevenShape` mapping shared by elevenlabs and
/// gemini. Gemin's prebuilt list carries only `voice_id`/`name`/`labels`, so the
/// result has no `category` key at all (`undefined` is dropped by JSON.stringify).
fn normalize_gemini(raw: Vec<Value>) -> Vec<Value> {
    raw.into_iter()
        .map(|v| {
            let language = v
                .pointer("/labels/language")
                .and_then(Value::as_str)
                .unwrap_or("en");
            let lang = language.split('-').next().unwrap_or("en");
            let mut out = json!({
                "id": v.get("voice_id").cloned().unwrap_or(Value::Null),
                "name": v.get("name").cloned().unwrap_or(Value::Null),
                "locale": language,
                "lang": lang,
                "country": "",
                "countryName": "",
                "langName": lang_name(lang),
                "gender": v.pointer("/labels/gender").cloned().unwrap_or(json!("")),
            });
            if let Some(category) = v.get("category") {
                out["category"] = category.clone();
            }
            out
        })
        .collect()
}

fn normalize_eleven(raw: Value) -> Vec<Value> {
    raw.get("voices")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .map(|v| {
                    let language = v
                        .pointer("/labels/language")
                        .and_then(Value::as_str)
                        .unwrap_or("en");
                    let lang = language.split('-').next().unwrap_or("en");
                    json!({
                        "id": v.get("voice_id").cloned().unwrap_or(Value::Null),
                        "name": v.get("name").cloned().unwrap_or(Value::Null),
                        "locale": language,
                        "lang": lang,
                        "country": "",
                        "countryName": "",
                        "langName": lang_name(lang),
                        "gender": v.pointer("/labels/gender").cloned().unwrap_or(json!("")),
                        "category": v.get("category").cloned().unwrap_or(json!("")),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The dedicated route's grouping (`elevenlabs/voices/route.js:26-60`): every
/// voice lands under its primary `labels.language` (default `en`) and again under
/// each `verified_languages[].language`, deduped by `voice_id` per language, and
/// carries `free_users_allowed` instead of the shared normalizer's extra fields.
fn group_by_eleven_langs(raw: Value, lang_filter: Option<&str>) -> Value {
    let voices = raw
        .get("voices")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut by_lang: Map<String, Value> = Map::new();
    let add = |code: &str, voice: &Value, by_lang: &mut Map<String, Value>| {
        let entry = by_lang
            .entry(code.to_string())
            .or_insert_with(|| json!({ "code": code, "name": lang_name(code), "voices": [] }));
        let list = entry.get_mut("voices").and_then(Value::as_array_mut);
        let Some(list) = list else { return };
        let id = voice.get("voice_id").cloned().unwrap_or(Value::Null);
        if list.iter().any(|v| v.get("id") == Some(&id)) {
            return;
        }
        let free = voice.get("category").and_then(Value::as_str) == Some("premade")
            || voice.get("is_owner") == Some(&Value::Bool(true));
        list.push(json!({
            "id": id,
            "name": voice.get("name").cloned().unwrap_or(Value::Null),
            "gender": voice.pointer("/labels/gender").cloned().unwrap_or(json!("")),
            "lang": code,
            "free_users_allowed": free,
        }));
    };
    for voice in &voices {
        let primary = voice
            .pointer("/labels/language")
            .and_then(Value::as_str)
            .unwrap_or("en");
        add(primary, voice, &mut by_lang);
        for vl in voice
            .get("verified_languages")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
        {
            if let Some(code) = vl.get("language").and_then(Value::as_str) {
                if code != primary {
                    add(code, voice, &mut by_lang);
                }
            }
        }
    }
    if let Some(lang) = lang_filter {
        return json!({ "voices": by_lang.get(lang).cloned().unwrap_or(json!([])) });
    }
    let mut languages: Vec<Value> = by_lang.values().cloned().collect();
    languages.sort_by(|a, b| {
        locale_compare(
            a.get("name").and_then(Value::as_str).unwrap_or(""),
            b.get("name").and_then(Value::as_str).unwrap_or(""),
        )
    });
    json!({ "languages": languages, "byLang": Value::Object(by_lang) })
}

async fn elevenlabs_voices(
    State(state): State<Arc<AppState>>,
    Query(q): Query<VoicesQuery>,
) -> Response {
    // `elevenlabs/voices/route.js:17-20`: no stored connection is a 400, and any
    // other failure falls through to the `catch` at 502.
    let Some(key) = api_key_for(&state, "elevenlabs") else {
        return err_json(StatusCode::BAD_REQUEST, "No ElevenLabs connection found");
    };
    match fetch_elevenlabs(&state.http, &key).await {
        Ok(raw) => Json(group_by_eleven_langs(
            raw,
            q.lang.as_deref().filter(|l| !l.is_empty()),
        ))
        .into_response(),
        Err(e) => err_json(StatusCode::BAD_GATEWAY, &e),
    }
}

/// The static fallback list: `TTS_MODELS_CONFIG.elevenlabs.models`
/// (`open-sse/config/ttsModels.js`), read from the generated `config-core` table
/// so the six entries and their field order stay in sync with the oracle.
fn elevenlabs_static_models() -> Vec<Value> {
    config_core::tts::tts_provider("elevenlabs")
        .map(|p| p.models.iter().map(|m| m.to_json()).collect())
        .unwrap_or_default()
}

async fn elevenlabs_models(State(state): State<Arc<AppState>>) -> Response {
    let fallback = json!({ "models": elevenlabs_static_models(), "source": "static" });
    let Some(key) = api_key_for(&state, "elevenlabs") else {
        return Json(fallback).into_response();
    };
    let res = state
        .http
        .get("https://api.elevenlabs.io/v1/models")
        .timeout(std::time::Duration::from_secs(20))
        .header("xi-api-key", &key)
        .send()
        .await;
    let Ok(res) = res else {
        return Json(fallback).into_response();
    };
    if !res.status().is_success() {
        return Json(fallback).into_response();
    }
    let Ok(data) = res.json::<Value>().await else {
        return Json(fallback).into_response();
    };
    let models: Vec<Value> = data
        .as_array()
        .map(|list| {
            list.iter()
                .filter(|m| m.get("can_do_text_to_speech") == Some(&Value::Bool(true)))
                .filter(|m| m.get("requires_alpha_access") != Some(&Value::Bool(true)))
                .map(|m| {
                    let id = m.get("model_id").and_then(Value::as_str).unwrap_or("");
                    json!({
                        "id": id,
                        "name": m.get("name").and_then(Value::as_str).unwrap_or(id),
                        "type": "tts",
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    if models.is_empty() {
        Json(fallback).into_response()
    } else {
        Json(json!({ "models": models, "source": "live" })).into_response()
    }
}

async fn fetch_deepgram_voices(state: &AppState) -> Result<Value, String> {
    let key =
        api_key_for(state, "deepgram").ok_or_else(|| "No Deepgram connection found".to_string())?;
    let res = state
        .http
        .get("https://api.deepgram.com/v1/models")
        .timeout(std::time::Duration::from_secs(20))
        .header("Authorization", format!("Token {key}"))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !res.status().is_success() {
        let status = res.status().as_u16();
        let text = res.text().await.unwrap_or_default();
        return Err(format!(
            "Deepgram API {status}: {}",
            if text.is_empty() {
                "Failed".into()
            } else {
                text
            }
        ));
    }
    let data: Value = res.json().await.unwrap_or_else(|_| json!({}));
    let mut voices = Vec::new();
    for model in data
        .get("tts")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let canonical = model
            .get("canonical_name")
            .and_then(Value::as_str)
            .unwrap_or("");
        let langs: Vec<String> = model
            .get("languages")
            .and_then(Value::as_array)
            .map(|l| {
                l.iter()
                    .filter_map(Value::as_str)
                    .map(String::from)
                    .collect()
            })
            .filter(|l: &Vec<String>| !l.is_empty())
            .unwrap_or_else(|| vec![canonical.rsplit('-').next().unwrap_or("en").to_string()]);
        let name = model
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or(canonical);
        let gender = model
            .pointer("/metadata/tags")
            .and_then(Value::as_array)
            .and_then(|tags| {
                tags.iter().find_map(|t| match t.as_str() {
                    Some("masculine") | Some("feminine") => t.as_str().map(String::from),
                    _ => None,
                })
            })
            .unwrap_or_default();
        for lang in langs {
            voices.push(json!({ "id": canonical, "name": name, "gender": gender, "lang": lang }));
        }
    }
    Ok(Value::Array(voices))
}

async fn fetch_inworld_voices(state: &AppState) -> Result<Value, String> {
    let key =
        api_key_for(state, "inworld").ok_or_else(|| "No Inworld connection found".to_string())?;
    let res = state
        .http
        .get("https://api.inworld.ai/tts/v1/voices")
        .timeout(std::time::Duration::from_secs(20))
        .header("Authorization", format!("Basic {key}"))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !res.status().is_success() {
        let status = res.status().as_u16();
        let text = res.text().await.unwrap_or_default();
        return Err(format!(
            "Inworld API {status}: {}",
            if text.is_empty() {
                "Failed".into()
            } else {
                text
            }
        ));
    }
    let data: Value = res.json().await.unwrap_or_else(|_| json!({}));
    let mut voices = Vec::new();
    for voice in data
        .get("voices")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let id = voice.get("voiceId").and_then(Value::as_str).unwrap_or("");
        let name = voice
            .get("displayName")
            .and_then(Value::as_str)
            .unwrap_or(id);
        let gender = voice.get("gender").and_then(Value::as_str).unwrap_or("");
        let langs: Vec<String> = voice
            .get("languages")
            .and_then(Value::as_array)
            .map(|l| {
                l.iter()
                    .filter_map(Value::as_str)
                    .map(String::from)
                    .collect()
            })
            .filter(|l: &Vec<String>| !l.is_empty())
            .unwrap_or_else(|| vec!["en".into()]);
        for lang in langs {
            voices.push(json!({ "id": id, "name": name, "gender": gender, "lang": lang }));
        }
    }
    Ok(Value::Array(voices))
}

async fn deepgram_voices(
    State(state): State<Arc<AppState>>,
    Query(q): Query<VoicesQuery>,
) -> Response {
    if api_key_for(&state, "deepgram").is_none() {
        return err_json(StatusCode::BAD_REQUEST, "No Deepgram connection found");
    }
    match fetch_deepgram_voices(&state).await {
        Ok(voices) => Json(group_by_lang(
            voices.as_array().cloned().unwrap_or_default(),
            q.lang.as_deref().filter(|l| !l.is_empty()),
            false,
        ))
        .into_response(),
        Err(msg) => err_json(StatusCode::BAD_GATEWAY, &msg),
    }
}

async fn inworld_voices(
    State(state): State<Arc<AppState>>,
    Query(q): Query<VoicesQuery>,
) -> Response {
    if api_key_for(&state, "inworld").is_none() {
        return err_json(StatusCode::BAD_REQUEST, "No Inworld connection found");
    }
    match fetch_inworld_voices(&state).await {
        Ok(voices) => Json(group_by_lang(
            voices.as_array().cloned().unwrap_or_default(),
            q.lang.as_deref().filter(|l| !l.is_empty()),
            false,
        ))
        .into_response(),
        Err(msg) => err_json(StatusCode::BAD_GATEWAY, &msg),
    }
}

async fn minimax_voices(
    State(state): State<Arc<AppState>>,
    Query(q): Query<VoicesQuery>,
) -> Response {
    let provider = if q.provider.as_deref() == Some("minimax-cn") {
        "minimax-cn"
    } else {
        "minimax"
    };
    let Some(key) = api_key_for(&state, provider) else {
        return err_json(
            StatusCode::BAD_REQUEST,
            &format!("No {provider} connection found"),
        );
    };
    let endpoint = if provider == "minimax-cn" {
        "https://api.minimaxi.com/v1/get_voice"
    } else {
        "https://api.minimax.io/v1/get_voice"
    };
    let voice_type = q.voice_type.clone().unwrap_or_else(|| "all".into());
    let res = state
        .http
        .post(endpoint)
        .timeout(std::time::Duration::from_secs(20))
        .bearer_auth(&key)
        .json(&json!({ "voice_type": voice_type }))
        .send()
        .await;
    let res = match res {
        Ok(r) => r,
        Err(e) => return err_json(StatusCode::BAD_GATEWAY, &e.to_string()),
    };
    let status = res.status().as_u16();
    let ok = res.status().is_success();
    let text = res.text().await.unwrap_or_default();
    let data: Value = serde_json::from_str(&text).unwrap_or_else(|_| json!({}));
    let base = data
        .get("base_resp")
        .or_else(|| data.get("baseResp"))
        .cloned()
        .unwrap_or_else(|| json!({}));
    let code = base
        .get("status_code")
        .or_else(|| base.get("statusCode"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let message = base
        .get("status_msg")
        .or_else(|| base.get("statusMsg"))
        .or_else(|| data.get("message"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if !ok {
        return err_json(
            StatusCode::BAD_GATEWAY,
            &format!(
                "MiniMax API {status}: {}",
                if message.is_empty() {
                    text.clone()
                } else {
                    message.to_string()
                }
            ),
        );
    }
    if code != 0 {
        return err_json(
            StatusCode::BAD_GATEWAY,
            if message.is_empty() {
                "MiniMax voice API error"
            } else {
                message
            },
        );
    }
    let normalized = normalize_minimax(&data);
    let lang = q.lang.as_deref().filter(|l| !l.is_empty());
    if let Some(lang) = lang {
        let voices = normalized
            .get("byLang")
            .and_then(|b| b.get(lang))
            .and_then(|g| g.get("voices"))
            .cloned()
            .unwrap_or_else(|| json!([]));
        return Json(json!({ "voices": voices })).into_response();
    }
    Json(normalized).into_response()
}

/// `normalizeMiniMaxVoices(data)`.
pub fn normalize_minimax(data: &Value) -> Value {
    const GROUPS: &[(&str, &str)] = &[
        ("system_voice", "System"),
        ("voice_cloning", "Cloned"),
        ("voice_generation", "Generated"),
        ("music_generation", "Music"),
    ];
    let mut by_lang: Map<String, Value> = Map::new();
    let mut order: Vec<String> = Vec::new();
    for (key, label) in GROUPS {
        let Some(list) = data.get(*key).and_then(Value::as_array) else {
            continue;
        };
        for item in list {
            let id = item
                .get("voice_id")
                .or_else(|| item.get("voiceId"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if id.is_empty() {
                continue;
            }
            let voice_name = item
                .get("voice_name")
                .or_else(|| item.get("voiceName"))
                .and_then(Value::as_str)
                .unwrap_or(id);
            let lang = if *key == "system_voice" {
                let head = id.split('_').next().unwrap_or("");
                if id.contains('_') && !head.is_empty() {
                    head.to_string()
                } else {
                    "Custom".to_string()
                }
            } else {
                "Custom".to_string()
            };
            let display = if *key == "system_voice" {
                voice_name.to_string()
            } else {
                format!("{voice_name} · {label}")
            };
            if !by_lang.contains_key(&lang) {
                order.push(lang.clone());
                by_lang.insert(
                    lang.clone(),
                    json!({ "code": lang, "name": lang, "voices": [] }),
                );
            }
            let entry = by_lang.get_mut(&lang).expect("just inserted");
            let list = entry
                .get_mut("voices")
                .and_then(Value::as_array_mut)
                .expect("array");
            if list
                .iter()
                .any(|v| v.get("id").and_then(Value::as_str) == Some(id))
            {
                continue;
            }
            list.push(json!({
                "id": id,
                "name": display,
                "lang": lang,
                "category": key,
            }));
        }
    }
    let mut languages: Vec<Value> = order
        .iter()
        .filter_map(|k| by_lang.get(k).cloned())
        .collect();
    languages.sort_by(|a, b| {
        let ac = a.get("code").and_then(Value::as_str).unwrap_or("");
        let bc = b.get("code").and_then(Value::as_str).unwrap_or("");
        // "Custom" sorts last; everything else by name.
        match (ac == "Custom", bc == "Custom") {
            (true, false) => std::cmp::Ordering::Greater,
            (false, true) => std::cmp::Ordering::Less,
            _ => locale_compare(ac, bc),
        }
    });
    for lang in languages.iter_mut() {
        if let Some(list) = lang.get_mut("voices").and_then(Value::as_array_mut) {
            list.sort_by(|a, b| {
                locale_compare(
                    a.get("name").and_then(Value::as_str).unwrap_or(""),
                    b.get("name").and_then(Value::as_str).unwrap_or(""),
                )
            });
        }
    }
    json!({ "languages": languages, "byLang": Value::Object(by_lang) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edge_voices_group_by_language() {
        let raw = json!([
            { "ShortName": "vi-VN-HoaiMyNeural", "Locale": "vi-VN",
              "FriendlyName": "Microsoft HoaiMy Online (Natural) - Vietnamese (Vietnam)", "Gender": "Female" },
            { "ShortName": "en-US-AriaNeural", "Locale": "en-US",
              "FriendlyName": "Microsoft Aria Online (Natural) - English (United States)", "Gender": "Female" },
        ]);
        let grouped = group_by_lang(normalize_edge(raw), None, true);
        assert_eq!(grouped["byLang"]["vi"]["name"], json!("Vietnamese"));
        // `.replace(" Online (Natural) - ", " (")` on
        // "Microsoft HoaiMy Online (Natural) - Vietnamese (Vietnam)".
        assert_eq!(
            grouped["byLang"]["vi"]["voices"][0]["name"],
            json!("HoaiMy (Vietnamese (Vietnam)")
        );
        assert_eq!(grouped["languages"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn lang_filter_returns_only_voices() {
        let raw = json!([
            { "ShortName": "vi-VN-X", "Locale": "vi-VN", "FriendlyName": "X", "Gender": "Female" },
            { "ShortName": "en-US-Y", "Locale": "en-US", "FriendlyName": "Y", "Gender": "Male" },
        ]);
        let out = group_by_lang(normalize_edge(raw), Some("en"), true);
        assert_eq!(out["voices"].as_array().unwrap().len(), 1);
        assert!(out.get("languages").is_none());
    }

    #[test]
    fn minimax_groups_and_sorts_custom_last() {
        let data = json!({
            "system_voice": [
                { "voice_id": "en_female_1", "voice_name": "Alpha" },
                { "voice_id": "vi_male_1", "voice_name": "Beta" },
            ],
            "voice_cloning": [{ "voice_id": "custom-1", "voice_name": "Mine" }],
        });
        let out = normalize_minimax(&data);
        let languages = out["languages"].as_array().unwrap();
        assert_eq!(languages.last().unwrap()["code"], json!("Custom"));
        assert_eq!(out["byLang"]["en"]["voices"][0]["name"], json!("Alpha"));
        assert_eq!(
            out["byLang"]["Custom"]["voices"][0]["name"],
            json!("Mine · Cloned")
        );
    }

    #[test]
    fn locale_compare_matches_icu_order() {
        // `Intl.Collator("en")` primary strength: case- and accent-blind.
        let mut langs = vec![
            "Marathi",
            "Māori",
            "Malay",
            "Volapük",
            "Norwegian Bokmål",
            "Zulu",
        ];
        langs.sort_by(|a, b| locale_compare(a, b));
        assert_eq!(
            langs,
            vec![
                "Malay",
                "Māori",
                "Marathi",
                "Norwegian Bokmål",
                "Volapük",
                "Zulu"
            ]
        );

        let mut countries = vec!["Albania", "Åland Islands", "Zimbabwe", "Côte d’Ivoire"];
        countries.sort_by(|a, b| locale_compare(a, b));
        assert_eq!(
            countries,
            vec!["Åland Islands", "Albania", "Côte d’Ivoire", "Zimbabwe"]
        );

        // Punctuation weighs below letters, matching ICU.
        assert_eq!(
            locale_compare("Bingtang · System", "Candy · Cloned"),
            std::cmp::Ordering::Less
        );
        assert_eq!(
            locale_compare("Sweet_Girl", "Sweetgirl"),
            std::cmp::Ordering::Less
        );
        // `Intl.DisplayNames` resolves these; they must not echo the raw code.
        for (code, name) in [
            ("in", "Indonesian"),
            ("iw", "Hebrew"),
            ("ji", "Yiddish"),
            ("jw", "Javanese"),
            ("mo", "Romanian"),
            ("sh", "Serbian (Latin)"),
        ] {
            assert_eq!(lang_name(code), name);
        }
    }
}

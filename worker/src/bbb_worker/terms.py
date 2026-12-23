"""Offline phonetic correction of project glossary terms in ASR transcripts.

Standard library only; no model is involved. Disabled when `BBB_TERM_CORRECT=off`.
"""

from __future__ import annotations

import os
import re
from collections.abc import Collection, Iterator, Mapping, Sequence
from dataclasses import dataclass
from typing import Any

# Set to "off" (case-insensitive) to disable offline glossary term correction.
TERM_CORRECT_VARIABLE = "BBB_TERM_CORRECT"

# A word may carry an inner apostrophe or hyphen: firmware'u, GNSS-u.
_TOKEN = re.compile(r"[^\W_]+(?:['’\-][^\W_]+)*")
_JOINERS = re.compile(r"['’\-\s_]")

# Case endings of borrowed nouns in Polish, longest first.
ENDINGS = (
    "ami", "ach", "owi", "ów", "om", "em", "ie", "ą", "ę", "a", "u", "y", "i", "e", "o",
)  # fmt: skip

# Spelling to a rough sound key, applied in order. Polish diacritics (ą, ę, ć, ń, ó, ś, ź,
# ż) and native Polish "c" / "ow" / "ea" are kept distinct so ordinary Polish words do not
# collapse onto foreign terms.
_SOUNDS = (
    ("que", "k"), ("qua", "kwa"), ("qui", "kwi"), ("quo", "kwo"), ("qu", "ku"),
    ("dż", "j"), ("dź", "j"), ("dzi", "ji"),
    ("tch", "C"), ("cz", "C"), ("sh", "S"), ("sz", "S"),
    ("sch", "sk"), ("ck", "k"), ("ph", "f"), ("th", "t"), ("wh", "w"),
    ("ch", "h"), ("x", "ks"),
    ("ware", "wer"), ("ajer", "ir"), ("wire", "wir"), ("guard", "gard"),
    ("ue", "u"), ("oł", "o"), ("oa", "o"), ("ou", "au"),
    ("ay", "e"), ("ej", "e"), ("ey", "e"),
    ("aj", "i"), ("ai", "i"), ("ee", "i"), ("oo", "u"),
    ("q", "k"), ("v", "w"), ("ł", "w"), ("y", "i"),
)  # fmt: skip

# Extra rules applied only to glossary terms (often English spelling) so their key meets
# Polish phonetic ASR output ("doker" -> "Docker", "sertbot" -> "Certbot") without turning
# Polish "c" (/ts/) or "ch" (/x/) in transcript words into "k" / "s" / "cz".
_TERM_SOUNDS = (
    ("que", "k"), ("qua", "kwa"), ("qui", "kwi"), ("quo", "kwo"), ("qu", "ku"),
    ("dż", "j"), ("dź", "j"), ("dzi", "ji"),
    ("share", "Ser"), ("wire", "wir"), ("guard", "gard"),
    ("base", "bes"), ("ange", "enj"), ("tion", "Sin"), ("you", "ju"),
    ("tch", "C"), ("cz", "C"), ("sh", "S"), ("sz", "S"),
    ("sch", "sk"), ("ck", "k"), ("ph", "f"), ("th", "t"), ("wh", "w"),
    ("chr", "hr"), ("chm", "hm"), ("ch", "C"), ("x", "ks"),
    ("ware", "wer"), ("ue", "u"), ("oł", "o"), ("oa", "o"), ("ou", "au"),
    ("ay", "e"), ("ej", "e"), ("ey", "e"),
    ("aj", "i"), ("ai", "i"), ("ee", "i"), ("oo", "u"),
    ("ce", "se"), ("ci", "si"), ("cy", "si"), ("c", "k"),
    ("q", "k"), ("v", "w"), ("ł", "w"), ("y", "i"),
)  # fmt: skip
# Digits are never collapsed: "33" and "3" are different numbers.
_DOUBLES = re.compile(r"([^\d])\1+")
_DIGITS = re.compile(r"\d+")
_PL_DIACRITICS = frozenset("ąćęłńóśźż")
_VOWELS = frozenset("aeiouąęó")
# Plausible phonetic consonant confusions; unrelated consonant swaps (p/m, c/l, t/z) cost 2.
_RELATED_CONSONANTS = frozenset(
    frozenset(pair)
    for pair in (
        "pb", "pf", "td", "kg", "fw", "sz", "SC", "sS", "cs", "ck",
        "gj", "ij", "tf", "ts", "hk", "hC", "hS", "jS",
    )
)  # fmt: skip

# Polish closed-class words (prepositions, conjunctions, particles, pronouns, auxiliaries).
# Never rewritten on their own and never glued onto a neighbouring word in split-word joins.
_PL_FUNCTION_WORDS = frozenset(
    (  # noqa: SIM905
        "w we z ze o u na do po za od ode dla bez beze pod pode nad nade przed przede "
        "przez przeze przy między pomiędzy wobec według około obok poza ponad poprzez wśród "
        "zamiast mimo pomimo przeciw przeciwko dzięki wskutek względem podczas wokół wzdłuż "
        "oprócz prócz ku aż "
        "i a ale lecz ani lub albo czy że iż aby żeby by bo ponieważ gdyż więc zatem toteż "
        "jednak jednakże natomiast zaś czyli mianowicie chociaż choć jeśli jeżeli gdyby skoro "
        "kiedy gdy zanim dopóki odkąd póki jak jako niż niżby nie tak też także również już "
        "jeszcze nawet tylko jedynie właśnie akurat może chyba raczej prawie niemal zupełnie "
        "całkiem bardzo dość dosyć zbyt tutaj tu tam stąd stamtąd wtedy wówczas potem później "
        "wcześniej teraz obecnie dziś dzisiaj wczoraj jutro zaraz wkrótce zawsze nigdy często "
        "rzadko czasem czasami zwykle zazwyczaj ponownie znowu znów wciąż nadal ciągle ledwo "
        "wcale owszem oczywiście niestety pewnie zapewne podobno rzekomo widocznie przecież "
        "bowiem wreszcie nareszcie no oj hej "
        "ja mnie mi mną ty ciebie cię tobie ci tobą on jego go niego jemu mu niemu nim ona "
        "jej niej ją nią ono my nas nam nami wy was wam wami oni one ich nich im nimi się "
        "siebie sobie sobą mój moja moje mojego mojej mojemu moim moją moi moich moimi twój "
        "twoja twoje swój swoja swoje swojego swojej swoim swoją swoich swoimi nasz nasza "
        "nasze naszego naszej naszemu naszym naszą nasi naszych naszymi wasz wasza wasze ten "
        "ta to tego tej temu tym tą tę te tych tymi tamten tamta tamto tamtego tamtej tamtym "
        "tamtą tamtych taki taka takie takiego takiej takiemu takim taką tacy takich takimi "
        "sam sama samo samego samej samemu samym samą sami same samych samymi cały cała całe "
        "całego całej całym całą cali całych całymi każdy każda każde każdego każdej każdemu "
        "każdym każdą wszyscy wszystkie wszystko wszystkiego wszystkiemu wszystkim wszystkimi "
        "żaden żadna żadne żadnego żadnej żadnym żadną żadnych inny inna inne innego innej "
        "innemu innym inną inni innych innymi który która które którego której któremu którym "
        "którą którzy których którymi jaki jaka jakie jakiego jakiej jakiemu jakim jaką jacy "
        "jakich jakimi kto kogo komu kim co czego czemu czym ktoś kogoś komuś kimś coś czegoś "
        "czemuś czymś nikt nikogo nikomu nikim nic niczego niczemu niczym jakiś jakaś jakieś "
        "jakiegoś jakiejś jakimś jakąś jakichś któryś któraś któreś gdzie skąd dokąd którędy "
        "gdzieś nigdzie wszędzie kiedyś ile ilu kilka kilku kilkanaście kilkadziesiąt wiele "
        "wielu dużo mało mniej więcej najwięcej najmniej trochę nieco parę paru oba obie oboje "
        "obu obaj obydwa obydwie "
        "być jestem jesteś jest jesteśmy jesteście są był była było byli były byłem byłam "
        "byłeś byłaś byliśmy byłyśmy będę będziesz będzie będziemy będziecie będą bądź byłby "
        "byłaby byłoby byliby byłyby mieć mam masz ma mamy macie mają miał miała miało mieli "
        "miały miałem miałam miałby móc mogę możesz możemy możecie mogą mógł mogła mogło mogli "
        "mogły musieć muszę musisz musi musimy musicie muszą musiał musiała musiało musieli "
        "musiały chcieć chcę chcesz chce chcemy chcecie chcą chciał chciała chciało chcieli "
        "chciały wiedzieć wiem wiesz wie wiemy wiecie wiedzą wiedział wiedziała robić robię "
        "robisz robi robimy robicie robią robił robiła zrobić zrobię zrobi zrobimy zrobili "
        "trzeba warto można należy widać słychać wiadomo brak brakuje dać daje dają dał dała "
        "dało dali brać bierze wziąć wziął iść idzie idą poszedł poszła pójść przyjść wyjść "
        "wejść znaleźć znać znam zna znają mówić mówię mówi mówimy mówią mówił powiedzieć "
        "powiem powie powiedział powiedziała widzieć widzę widzi widzimy widzą widział myśleć "
        "myślę myśli myślimy myślą pan pani pana panu panie państwa"
    ).split()
)

# English closed-class words, treated like the Polish ones inside multi-word candidates.
_EN_FUNCTION_WORDS = frozenset(
    (  # noqa: SIM905
        "a an and are as at be but by can do for from had has have he her his i if in is it its "
        "may me my no not of off on or our out she so than that the their them then there these "
        "they this to up us was we were will with would you your"
    ).split()
)

# Polish surnames by ending. A heard word with an adjectival or patronymic ending is never
# rewritten; a capitalised glossary word with any of these endings gets no sound matching.
_HEARD_SURNAME = re.compile(
    r"(?:(?:sk|ck|dzk)(?:i|a|ie|ą|iego|iej|iemu|im|imi|ich|ę)|(?:icz|czyk)(?:a|owi|em|u|ów|om)?)$"
)
_TERM_SURNAME = re.compile(r"(?:ski|ska|cki|cka|dzki|dzka|icz|czyk|ak|ik|yk|uk)$")

# Sound-only matching of one heard word needs keys at least this long; shorter words collide
# with ordinary words ("white"/"Vite", "kady"/"Caddy").
_MIN_SINGLE_KEY = 5
# An inexact (fuzzy) match needs keys at least this long ("rather" is not "router").
_MIN_FUZZY_KEY = 7

# How Polish and English spell a shared word differently. A heard word that equals the term
# after these rules is most likely a word of its own ("wektor", "konsul", "piton").
_LOAN_SPELLING = (
    (re.compile("qu"), "kw"),
    (re.compile("x"), "ks"),
    (re.compile("ph"), "f"),
    (re.compile("th"), "t"),
    (re.compile("c(?![khzeiy])"), "k"),
    (re.compile("v"), "w"),
    (re.compile("y"), "i"),
)

# Everyday Polish words, names, numerals, calendar terms and stems prone to colliding with
# glossary entries. Checked against both the full lowercase word and its declined stem.
_PL_COMMON_STEMS = frozenset(
    (  # noqa: SIM905
        # Polish first names
        "adam agnieszka alicja amelia andrzej ania anna antek antoni arek arkadiusz artur "
        "asia barbara bartek bartosz basia beata błażej bogdan borys bruno cezar cezary "
        "czesław damian daniel danuta darek dariusz dawid dominika dorota edward elżbieta "
        "eryk eugeniusz ewa filip franek franciszek gabriel gosia grażyna grzegorz halina "
        "hania hanna henryk hubert ignacy igor irena iwona iza izabela jacek jakub jan "
        "janek janina jarek jarosław jerzy joanna julia justyna kacper kamil karol karolina "
        "kasia katarzyna kazimierz kinga klaudia konrad krystyna krzysztof kuba lena leon "
        "leszek łucja łukasz lukasz maciej maciek magda magdalena maja maks maksymilian "
        "małgorzata marcin marek maria mariusz marta martyna marzena mateusz michał michal "
        "mieczysław mikołaj mirek mirosław monika natalia nina norbert ola oliwia oliwier "
        "oskar patrycja patryk paweł pawel paulina piotr piotrek przemek przemysław radek "
        "radosław rafał rafal renata robert roman ryszard sebastian sławek sławomir "
        "stanisław stefan sylwia szymon tadeusz teresa tomasz tomek tymek tymoteusz "
        "urszula waldemar weronika wiesław wiktor wiktoria witold władysław wojciech "
        "wojtek zbigniew zenon zofia zosia zuza zuzanna zygmunt "
        # Calendar & numerals
        "poniedziałek poniedziałk wtorek wtork środa środ czwartek czwartk piątek piątk "
        "sobota sobot niedziela niedziel styczeń styczni luty lut marzec marc kwiecień "
        "kwietni maj czerwiec czerwc lipiec lipc sierpień sierpni wrzesień wrześni "
        "październik listopad grudzień grudni "
        "jeden jedna jedno dwa dwie trzy cztery pięć sześć siedem osiem dziewięć dziesięć "
        "jedenaście dwanaście trzynaście czternaście piętnaście szesnaście siedemnaście "
        "osiemnaście dziewiętnaście dwadzieścia trzydzieści czterdzieści pięćdziesiąt "
        "sto dwieście trzysta czterysta pięćset tysiąc tysięc milion miliard "
        "pierwsz drug trzec czwart piąt szóst siódm ósm dziewiąt dziesiąt dwudziest trzydziest "
        # High-collision ordinary Polish stems & meeting vocabulary
        "akceptacj analiz analizator arkusz audyt awari bajk balkon bank basen bateri "
        "bezpieczn biur biurk blok błąd błęd boczn bocznik bram brak budow budżet bufor "
        "całośc cel cen certyfikat certyfikacj chwil chleb chmur cich cięz ciężk ciśnieni "
        "czas częśc czujnik czyst dal dalek dan dat decyzj deszcz dług długi dłuż dławik "
        "dobr dokument dokumentacj doln dom domen dostaw dostawc dostęp drog druk drzew "
        "drzwi duż dyrektor dział działani dzieck dzień dzien efekt ekran element "
        "energi eskalacj estymacj etap faktur fal faz film filtr finans firm flag flaszk "
        "flot folder format funkcj głow głos główn godzin gotow gór grup gwarancj "
        "hal hamowni harmonogram hasł hełm homologacj host ilośc informacj instrukcj "
        "inżynier jakośc jasn jednostk język kaban kabel kalendarz kalibracj kamer kanał "
        "kart katalog kaw kierownik klas klaster klastr kontener klatk klawisz klient klucz kod kolej kolejn koł "
        "kolor komend komentarz komunikat końc koniec konfiguracj konsol kontakt kont "
        "kontrahent kontrol kopi korek koszt kosztorys kraj krzesł krótk kształt kwadrant "
        "kwartał kwesti kwot lamp las lekk lew liczb licencj lider limit lini linia list "
        "listopad lokaln ludz makiet mał map margines mark materiał mecz medi metal metod "
        "metryk miast miejsc miesiąc miesięc minut moc model mokr moment montaż morz most "
        "myśl nadmiar nagran nakrętk napraw napięci narzędz następ następni nazw niedobór "
        "nieb nisk noc norm notatk now nową nowy numer obiad obiekt obraz obszar obsług "
        "obudow ocen odbior odbiór oddzieln odległośc odmow odpowied odpowiedz ofert ogień "
        "ogród okn okres opcj opis opóźnieni osob osobn ostatn ostrzeżeni otwart owoc "
        "paczk pakiet palec paliw pamięc pand papier parametr par partner pas pask pełn "
        "pewn pętl piask piec piłk piór pism plac plan planet plansz plastik plaż plecak "
        "plik płot płyt płytk początk początek podan podatek podział podmian podłog podmiot "
        "podpis podróż podstaw podwykonawc pojazd pokój pokryw polar połow połudn pomoc "
        "pomiar pomp pomysł poprawk poprzedn port postęp potrzeb powód powiadomieni "
        "powietrz poziom półk północ prac pracownik pras prawd praw prawe prawidłow "
        "prawy prezes prezentacj priorytet priorytetyzacj problem proces produkcj produkt "
        "profil program programist projekt prośb prost protokół protokoł prototyp prowadz "
        "prąd prób próbk próg prywatn przejści przekaźnik przesyłk przeszkod przetarg "
        "przetar przetwornic przetwornik przewod przewód przycisk przyczyn przykład "
        "przypadek publiczn punkt pytani rad radiat ram ramk raport rezerw rezerwacj "
        "rejestr rejestrator reklamacj rekrutacj retrospektyw ręk ręczn roboc rodz "
        "rodzaj rok rol rozmow rozmiar rozwiązani różn różnic ruch ruf rur ruszt ryb "
        "rynek rysunek ryzyk rząd rzecz rzek sal samolot schemat sekund seri serwer siatk "
        "sieci sieć siln silnik siłownik siostr skan sklep skład skok skór skrót skrypt "
        "skutek słab słońc słow słownik służb specyfikacj sprzedaż spraw sprawn sprzęgł "
        "sprzęt sprężyn "
        "stacj stabiln stał stan stanowisk standard star start statk status stoł stopn "
        "stos stron strumień struktur sufit such sum sytuacj sygnał system szaf szans "
        "szczegół szerokośc szerok ścieżk ślad śmieci śnieg środek środkow śrub świat "
        "światł szacunk szef szkic szkł szkoleni szkoł szkod szlak szum szybk szyb szyn "
        "tabel tablic tarc targ taśm temat temperatur termin test tłok tłumik tłumiąc "
        "tłumacz token tor torb towar tras traw trening treśc trójkąt trudn tryb tunel "
        "tward tydzień tygodn typ typow uchwyt udział układ ulic umow uprawnieni urządzeni "
        "usług ustawieni usterk uwag użytkownik wag wakacj walidacj walk walut warstw "
        "wartośc warunek warsztat ważn wąsk wątek wdrożeni wejści wersj weryfikacj "
        "wiadomośc wiadr wiar wiatr widok wieczór wiedz wietrz wirówk wizyt wkład własn "
        "włos wod woln wolt wpływ wrażeni wstępn wspól wspóln wtyczk wybior wybór wycen "
        "wycin wycina wydani wydatk wygląd wyjazd wyjści wykres wymiar wymian wynik "
        "wypadek wypłat wypowied wysok wysokośc wysyłk wystarcz wytrząsark wyłączn wzór "
        "wzorc wzorzec wzorcowani wzmacniacz wzrost zadań zadani zakłóceni zakres zakup "
        "zamek zamówieni zamkni zapas zapytani zapis zarząd zasad zasil zasilacz zastęp "
        "zatrudnieni zawór zbior zbiór zdarzeni zdaln zdani zdjęc zdrow zegar zespoł "
        "zespół zestaw zewnątrz zewnętrzn zgod zielon ziem zim zimn zł złącz zmian "
        "zmienn znak znaczeni znajom związk zwrot zwykł życi"
    ).split()
)

# Unmistakably Polish verb, participle, adjective and abstract-noun suffixes (never formed
# by declining a borrowed technical noun). Checked only on tokens of length >= 5/6.
_PL_INF_SUFFIXES = ("ać", "ić", "yć", "eć", "ąć", "nąć")
_PL_MORPH_SUFFIXES = (
    "liśmy", "łyśmy", "liście", "łyście", "ącego", "ącej", "ącemu", "ącym", "ących", "ącymi",
    "cyjnego", "cyjnej", "cyjnym", "cyjnych", "icznego", "icznej", "icznym", "icznych",
    "alnego", "alnej", "alnym", "alnych", "owego", "owej", "owemu", "owym", "owych", "owymi",
    "skiego", "skiej", "skim", "skich", "skimi", "ckiego", "ckiej", "ckim", "ckich", "ckimi",
    "anego", "anej", "anemu", "anym", "anych", "anymi", "onego", "onej", "onemu", "onym",
    "onych", "onymi", "nością", "ności", "ność", "stwem", "stwie", "stwa", "stwo", "ctwem",
    "ctwie", "ctwa", "ctwo", "cyjny", "cyjna", "cyjne", "cyjną", "iczny", "iczna", "iczne",
    "iczną", "alny", "alna", "alne", "alną", "ający", "ająca", "ające", "ującą", "ując",
    "ając", "wszy", "łszy", "łaby", "łoby", "liby", "łyby", "łem", "łam", "łeś", "łaś",
    "łby", "ący", "ąca", "ące", "ącą", "iąc", "ano", "ono", "ęto", "yto", "owy", "owa",
    "owe", "ową", "nego", "nej", "nemu", "nym", "nych", "nymi", "ego", "emu", "ych", "ich",
    "ymi", "imi",
)  # fmt: skip

_PL_STEM_STRIP = (
    "ami", "ach", "owi", "ów", "iem", "zie", "cie", "ście", "ze",
    "om", "em", "ie", "ą", "ę", "a", "u", "y", "i", "e", "o",
)  # fmt: skip

# Below this similarity of sound keys nothing is changed. 0.82 keeps five-letter keys
# exact ("lider" is a word of its own, not "lidar") and lets six letters differ in one
# phonetically plausible edit.
THRESHOLD = 0.82


def is_enabled() -> bool:
    """True unless `BBB_TERM_CORRECT` is set to `off` (case-insensitive)."""
    return os.environ.get(TERM_CORRECT_VARIABLE, "").strip().lower() != "off"


def normalize_glossary(glossary: Sequence[str] | None) -> list[str]:
    """Clean, non-empty glossary terms in order, deduplicated case-insensitively."""
    if not glossary:
        return []
    out: list[str] = []
    seen: set[str] = set()
    for raw in glossary:
        if not isinstance(raw, str):
            continue
        term = " ".join(raw.split())
        if not term or not _TOKEN.findall(term):
            continue
        key = term.casefold()
        if key in seen:
            continue
        seen.add(key)
        out.append(term)
    return out


def fold(text: str) -> str:
    """Comparison form: lower case without spaces, apostrophes and hyphens."""
    return _JOINERS.sub("", text.lower())


def _apply_sounds(text: str, rules: tuple[tuple[str, str], ...]) -> str:
    key = fold(text)
    for spelling, sound in rules:
        key = key.replace(spelling, sound)
    return _DOUBLES.sub(r"\1", key)


def sound_key(text: str) -> str:
    return _apply_sounds(text, _SOUNDS)


def _term_sound_key(text: str) -> str:
    key = fold(text)
    if key.startswith("yo"):
        key = "jo" + key[2:]
    for spelling, sound in _TERM_SOUNDS:
        key = key.replace(spelling, sound)
    return _DOUBLES.sub(r"\1", key)


def _is_polish_function_word(word: str) -> bool:
    return word.lower() in _PL_FUNCTION_WORDS


def _is_function_word(word: str) -> bool:
    return word.lower() in _EN_FUNCTION_WORDS or _is_polish_function_word(word)


def _digits(text: str) -> list[str]:
    return _DIGITS.findall(text)


def _loan_spelling(text: str) -> str:
    key = fold(text)
    for pattern, replacement in _LOAN_SPELLING:
        key = pattern.sub(replacement, key)
    return _DOUBLES.sub(r"\1", key)


def _is_name_like_term(term: str) -> bool:
    """True for a glossary entry holding a surname: only exact and inflected forms count."""
    return any(
        w[0].isupper() and not w.isupper() and _TERM_SURNAME.search(w.lower())
        for w in _TOKEN.findall(term)
    )


def _acronym_initial_slip(words: Sequence[str], term: str) -> bool:
    """True for "San bus" heard for "CAN bus": one acronym C heard as S, other words exact."""
    term_words = _TOKEN.findall(term)
    if len(words) < 2 or len(words) != len(term_words):
        return False
    slips = 0
    for heard, expected in zip(words, term_words, strict=True):
        if fold(heard) == fold(expected):
            continue
        acronym = len(expected) >= 3 and expected.isupper() and expected.startswith("C")
        if not acronym or heard.lower() != "s" + expected[1:].lower():
            return False
        slips += 1
    return slips == 1


def _is_polish_word(word: str) -> bool:
    """True when `word` looks like an ordinary Polish word (closed class, lexicon or suffix)."""
    low = word.lower()
    if not low or "-" in low or "'" in low or "’" in low:
        return False
    if low in _PL_FUNCTION_WORDS or low in _PL_COMMON_STEMS:
        return True
    if len(low) >= 5 and low.endswith(_PL_INF_SUFFIXES):
        return True
    if len(low) >= 6 and low.endswith(_PL_MORPH_SUFFIXES):
        return True
    for ending in _PL_STEM_STRIP:
        if low.endswith(ending) and len(low) - len(ending) >= 3:
            stem = low[: -len(ending)]
            if stem in _PL_COMMON_STEMS:
                return True
            if ending == "cie" and (stem + "t") in _PL_COMMON_STEMS:
                return True
            if ending == "ście" and (stem + "st") in _PL_COMMON_STEMS:
                return True
    return False


def _is_native_polish_term(term: str) -> bool:
    """True when a glossary entry is itself an ordinary Polish word (skip fuzzy rewriting)."""
    words = _TOKEN.findall(term)
    if not words:
        return False
    return all(any(ch in _PL_DIACRITICS for ch in w.lower()) or _is_polish_word(w) for w in words)


def _sub_cost(ca: str, cb: str) -> float:
    if ca == cb:
        return 0.0
    if (ca in _VOWELS and cb in _VOWELS) or frozenset((ca, cb)) in _RELATED_CONSONANTS:
        return 1.0
    return 2.0


def similarity(a: str, b: str, floor: float) -> float:
    """1 - weighted phonetic edit distance / longer length; 0.0 when below `floor`."""
    if a == b:
        return 1.0
    longest = max(len(a), len(b))
    if not a or not b or abs(len(a) - len(b)) > (1 - floor) * longest:
        return 0.0
    # Reject unrelated initial consonant swaps ("pakiety" vs "makiety", "cert..." vs "wer...").
    if _sub_cost(a[0], b[0]) > 1.0:
        return 0.0
    prev = [0.0]
    for cb in b:
        prev.append(prev[-1] + (1.0 if cb in _VOWELS else 1.5))
    for ca in a:
        del_cost = 1.0 if ca in _VOWELS else 1.5
        cur = [prev[0] + del_cost]
        for j, cb in enumerate(b, 1):
            ins_cost = 1.0 if cb in _VOWELS else 1.5
            cur.append(
                min(prev[j] + del_cost, cur[j - 1] + ins_cost, prev[j - 1] + _sub_cost(ca, cb))
            )
        prev = cur
    dist = prev[-1]
    max_dist = 1.5 if longest < 10 else 2.0
    if dist > max_dist:
        return 0.0
    score = 1.0 - dist / longest
    return score if score >= floor else 0.0


@dataclass(frozen=True)
class Correction:
    start: int
    end: int
    original: str
    replacement: str
    term: str
    score: float


def _declined(term: str, ending: str, forms: list[str] | None = None) -> str:
    """Attach a case ending the way it is written: GNSS-u, firmware'u, Jetsona, Ethernecie."""
    if not ending:
        return term
    last = term.split()[-1]
    if ending == "cie" and last.lower().endswith("t"):
        return f"{term[:-1]}cie"
    if ending == "ście" and last.lower().endswith("st"):
        return f"{term[:-2]}ście"
    if len(last) > 1 and last.isupper():
        return f"{term}-{ending}"
    if last.endswith("a") and len(last) > 3:
        if forms:
            dropped = fold(term[:-1] + ending)
            for form in forms:
                if fold(form) == dropped:
                    return form
        return f"{term[:-1]}{ending}"
    if last.endswith("e"):
        if forms:
            dropped = fold(term[:-1] + ending)
            for form in forms:
                if fold(form) == dropped:
                    return form
        return f"{term}'{ending}"
    return term + ending


def _exact_inflections(term: str) -> list[str]:
    """Folded Polish inflections of `term` that should be accepted as already correct."""
    stem = fold(term)
    if not stem:
        return []
    stems = [stem]
    if stem.endswith(("a", "e")) and len(stem) > 3:
        stems.append(stem[:-1])
    if stem.endswith("rzec") and len(stem) > 5:
        stems.append(stem[:-3] + "c")
    elif stem.endswith("ec") and len(stem) > 4:
        stems.append(stem[:-2] + "c")
    out: list[str] = []
    if "ó" in stem:
        o_stem = re.sub(r"ó([^ó]*)$", r"o\1", stem)
        stems.append(o_stem)
        if o_stem.endswith("ł"):
            out.append(o_stem[:-1] + "le")
    for s in stems:
        for ending in ENDINGS:
            out.append(s + ending)
        if len(s) >= 3:
            if s.endswith("r"):
                out.append(s + "ze")
            elif s.endswith("d"):
                out.append(s + "zie")
            elif s.endswith("st") and len(s) >= 4:
                out.append(s[:-2] + "ście")
            elif s.endswith("t") and len(s) >= 4:
                out.append(s[:-1] + "cie")
            elif s.endswith(("k", "g")) and len(s) >= 4:
                out.append(s + "iem")
    return out


class Corrector:
    def __init__(
        self,
        terms: Mapping[str, Sequence[str]] | Sequence[str],
        threshold: float = THRESHOLD,
    ) -> None:
        self.threshold = threshold
        self.words: dict[str, int] = {}  # term -> longest form in words
        self.exact: dict[str, str] = {}  # folded form -> term
        self._forms: dict[str, list[str]] = {}
        # Stem-only sound keys: (sound key, folded stem, term, needs_ending). Inflected forms
        # stay in `self.exact` so short stems never bypass the length guard when declined.
        self.keys: list[tuple[str, str, str, bool]] = []

        items: list[tuple[str, list[str]]]
        if isinstance(terms, Mapping):
            items = [(t, list(fs)) for t, fs in terms.items()]
        else:
            items = [(t, []) for t in normalize_glossary(terms)]

        for term, forms in items:
            folded = fold(term)
            if not folded or not _TOKEN.findall(term):
                continue
            self.words[term] = max(len(_TOKEN.findall(f)) for f in [term, *forms])
            self._forms[term] = list(forms)
            self.exact[folded] = term
            for form in forms:
                form_folded = fold(form)
                if form_folded:
                    self.exact.setdefault(form_folded, term)
            if not _is_native_polish_term(term) and not _is_name_like_term(term):
                term_key = _term_sound_key(term)
                if len(term_key) >= 3:
                    self.keys.append((term_key, folded, term, False))
                if folded.endswith(("a", "e")) and len(folded) > 4:
                    alt_key = _term_sound_key(term[:-1])
                    if len(alt_key) >= 4 and alt_key != term_key:
                        self.keys.append((alt_key, folded[:-1], term, True))
        for term in self.words:
            for inflected in _exact_inflections(term):
                self.exact.setdefault(inflected, term)
        self.max_words = max(self.words.values(), default=1)
        self._cache: dict[tuple[str, bool], tuple[float, str, str] | None] = {}

    def _candidate_stems(self, candidate: str) -> list[tuple[str, str, str]]:
        """Yield (stem, ending, required_term_suffix) candidates from a folded token."""
        stems: list[tuple[str, str, str]] = [(candidate, "", "")]
        if candidate.endswith("ze") and len(candidate) >= 5 and candidate[-3] == "r":
            stems.append((candidate[:-2], "ze", "r"))
        if candidate.endswith("zie") and len(candidate) >= 6 and candidate[-4] == "d":
            stems.append((candidate[:-3], "zie", "d"))
        if candidate.endswith("iem") and len(candidate) >= 6 and candidate[-4] in ("k", "g"):
            stems.append((candidate[:-3], "iem", ""))
        if candidate.endswith("ście") and len(candidate) >= 6:
            stems.append((candidate[:-4] + "st", "ście", "st"))
        elif candidate.endswith("cie") and len(candidate) >= 6:
            stems.append((candidate[:-3] + "t", "cie", "t"))
        for ending in ENDINGS:
            if candidate.endswith(ending) and len(candidate) - len(ending) >= 3:
                stems.append((candidate[: -len(ending)], ending, ""))
        return stems

    def _match(self, candidate: str, single: bool) -> tuple[float, str, str] | None:
        """Best (score, term, replacement) for a folded candidate, or None.

        `single` says the candidate was heard as one word.
        """
        if (candidate, single) in self._cache:
            return self._cache[candidate, single]
        best: tuple[float, str, str] | None = None
        digits = _digits(candidate)
        stems = self._candidate_stems(candidate)
        loans = {_loan_spelling(stem) for stem, _, _ in stems}
        for stem, ending, req_suffix in stems:
            key = sound_key(stem)
            if len(key) < 3:
                continue
            for term_key, term_folded, term, needs_ending in self.keys:
                # A number is never added, dropped or changed.
                if digits != _digits(term_folded):
                    continue
                if needs_ending and not ending:
                    continue
                if req_suffix and not term_folded.endswith(req_suffix):
                    continue
                if ending == "iem" and not term_folded.endswith(("k", "g")):
                    continue
                if stem == term_folded:
                    score = 1.0
                else:
                    shortest = min(len(key), len(term_key))
                    if single and shortest < _MIN_SINGLE_KEY:
                        continue
                    if (
                        single
                        and len(_TOKEN.findall(term)) == 1
                        and _loan_spelling(term_folded) in loans
                        and (len(term_key) < _MIN_FUZZY_KEY or not re.search("th|ph", term_folded))
                    ):
                        continue
                    # Both words of a two-word term together are more telling than one word.
                    fuzzy_min = _MIN_FUZZY_KEY - (len(_TOKEN.findall(term)) > 1)
                    floor = 1.0 if shortest < fuzzy_min else self.threshold
                    score = similarity(key, term_key, floor)
                if score and (best is None or score > best[0]):
                    best = (score, term, _declined(term, ending, self._forms.get(term)))
        self._cache[candidate, single] = best
        return best

    def _spans(self, text: str, max_words: int) -> Iterator[tuple[int, int, list[str]]]:
        """Yield (start, end, words) for runs of words separated by blanks only."""
        tokens = list(_TOKEN.finditer(text))
        for i in range(len(tokens)):
            for n in range(1, max_words + 1):
                run = tokens[i : i + n]
                if len(run) < n:
                    break
                if n > 1 and text[run[-2].end() : run[-1].start()].strip():
                    break
                yield run[0].start(), run[-1].end(), [t.group() for t in run]

    def _occurrences(self, text: str) -> list[tuple[int, int, str]]:
        """Non-overlapping (start, end, term) of the terms present in any known form."""
        found: list[tuple[int, int, str]] = []
        spans = sorted(self._spans(text, self.max_words), key=lambda s: (s[0], -len(s[2])))
        for start, end, words in spans:
            term = self.exact.get(fold("".join(words)))
            if term and len(words) <= self.words[term] and (not found or start >= found[-1][1]):
                found.append((start, end, term))
        return found

    def correct(self, text: str) -> tuple[str, list[Correction]]:
        if not self.keys or not text:
            return text, []
        taken = [(s, e) for s, e, _ in self._occurrences(text)]
        found: list[Correction] = []
        # One word more than the term: ASR splits unknown words ("li dar").
        for start, end, words in self._spans(text, self.max_words + 1):
            if any(start < e and s < end for s, e in taken):
                continue
            if any(_HEARD_SURNAME.search(w.lower()) for w in words):
                continue
            slip = next((t for t in self.words if _acronym_initial_slip(words, t)), None)
            if slip is not None:
                match = (0.9, slip, slip)
            elif len(words) == 1:
                if _is_polish_word(words[0]):
                    continue
                match = self._match(fold(words[0]), single=True)
            elif all(_is_polish_word(w) for w in words):
                continue
            else:
                match = self._match(fold("".join(words)), single=False)
            if match is None:
                continue
            score, term, replacement = match
            extra = len(words) - self.words[term]
            # A split word must sound exactly right and must not swallow function words. With
            # as many words as the term, a function word must be the term's own word.
            if extra > 1:
                continue
            if extra == 1 and (
                score < 1.0 or len(fold(term)) < 4 or any(_is_function_word(w) for w in words)
            ):
                continue
            term_words = {fold(w) for w in _TOKEN.findall(term)}
            if len(words) > 1 and any(
                _is_function_word(w) and fold(w) not in term_words for w in words
            ):
                continue
            original = text[start:end]
            if original == replacement:
                continue
            found.append(Correction(start, end, original, replacement, term, score))
        chosen: list[Correction] = []
        for c in sorted(found, key=lambda c: (-c.score, c.end - c.start, c.start)):
            if all(c.end <= o.start or o.end <= c.start for o in chosen):
                chosen.append(c)
        chosen.sort(key=lambda c: c.start)
        for c in reversed(chosen):
            text = text[: c.start] + c.replacement + text[c.end :]
        return text, chosen


def _word_char_map(
    words: Sequence[dict[str, Any]],
) -> tuple[str, list[tuple[int, int] | None]]:
    """Normalise word tokens like `transcript.join_words` and map every character back."""
    norm_chars: list[str] = []
    norm_map: list[tuple[int, int] | None] = []
    in_word = False
    for wi, word in enumerate(words):
        for ci, ch in enumerate(word["text"]):
            if ch.isspace():
                in_word = False
            else:
                if not in_word and norm_chars:
                    norm_chars.append(" ")
                    norm_map.append(None)
                norm_chars.append(ch)
                norm_map.append((wi, ci))
                in_word = True
    return "".join(norm_chars), norm_map


def _split_timestamps(start_ms: int, end_ms: int, parts: Sequence[str]) -> list[tuple[int, int]]:
    """Distribute `[start_ms, end_ms]` monotonically across `parts` by character length."""
    span_start = max(0, int(start_ms))
    span_end = max(span_start, int(end_ms))
    count = len(parts)
    if count <= 1:
        return [(span_start, span_end)]
    weights = [max(1, len(p)) for p in parts]
    total = sum(weights)
    out: list[tuple[int, int]] = []
    prev_end = span_start
    cum = 0
    for idx, weight in enumerate(weights):
        cum += weight
        w_start = span_start if idx == 0 else prev_end
        if idx == count - 1:
            w_end = span_end
        else:
            w_end = span_start + round((span_end - span_start) * cum / total)
            w_end = max(w_start, min(span_end, w_end))
        out.append((w_start, w_end))
        prev_end = w_end
    return out


def _apply_word_corrections(
    words: Sequence[dict[str, Any]],
    norm_map: Sequence[tuple[int, int] | None],
    corrections: Sequence[Correction],
) -> tuple[list[dict[str, Any]], list[tuple[int, int]]]:
    """Rewrite `words` for `corrections`, preserving monotonic word timestamps."""
    new_words = [
        {"start_ms": int(w["start_ms"]), "end_ms": int(w["end_ms"]), "text": str(w["text"])}
        for w in words
    ]
    spans: list[tuple[int, int]] = []
    located: list[tuple[Correction, int, int, int, int]] = []
    for c in corrections:
        start_loc = norm_map[c.start]
        end_loc = norm_map[c.end - 1]
        assert start_loc is not None and end_loc is not None
        start_wi, start_ci = start_loc
        end_wi, end_ci = end_loc
        span_start = int(words[start_wi]["start_ms"])
        span_end = max(span_start, int(words[end_wi]["end_ms"]))
        spans.append((span_start, span_end))
        located.append((c, start_wi, start_ci, end_wi, end_ci))

    for c, start_wi, start_ci, end_wi, end_ci in reversed(located):
        covered = new_words[start_wi : end_wi + 1]
        prefix = covered[0]["text"][:start_ci]
        suffix = covered[-1]["text"][end_ci + 1 :]
        rep_words = c.replacement.split()
        if not rep_words:
            continue
        if len(rep_words) == len(covered):
            replacement_entries: list[dict[str, Any]] = []
            for idx, (orig_w, rep_w) in enumerate(zip(covered, rep_words, strict=True)):
                lead = prefix if idx == 0 else " "
                trail = suffix if idx == len(rep_words) - 1 else ""
                replacement_entries.append(
                    {
                        "start_ms": orig_w["start_ms"],
                        "end_ms": orig_w["end_ms"],
                        "text": f"{lead}{rep_w}{trail}",
                    }
                )
        elif len(rep_words) == 1:
            span_start = covered[0]["start_ms"]
            span_end = max(span_start, covered[-1]["end_ms"])
            replacement_entries = [
                {
                    "start_ms": span_start,
                    "end_ms": span_end,
                    "text": f"{prefix}{rep_words[0]}{suffix}",
                }
            ]
        else:
            times = _split_timestamps(covered[0]["start_ms"], covered[-1]["end_ms"], rep_words)
            replacement_entries = []
            for idx, ((w_start, w_end), rep_w) in enumerate(zip(times, rep_words, strict=True)):
                lead = prefix if idx == 0 else " "
                trail = suffix if idx == len(rep_words) - 1 else ""
                replacement_entries.append(
                    {
                        "start_ms": w_start,
                        "end_ms": w_end,
                        "text": f"{lead}{rep_w}{trail}",
                    }
                )
        new_words[start_wi : end_wi + 1] = replacement_entries
    return new_words, spans


def correct_segment(
    segment: dict[str, Any], corrector: Corrector
) -> tuple[dict[str, Any], list[dict[str, Any]]]:
    """Correct glossary terms in one transcript segment while preserving valid word timestamps."""
    text = segment.get("text", "")
    words = segment.get("words") or []
    if not text:
        return segment, []

    if words:
        normalized, norm_map = _word_char_map(words)
        if normalized == text:
            corrected_text, corrections = corrector.correct(normalized)
            if not corrections:
                return segment, []
            new_words, spans = _apply_word_corrections(words, norm_map, corrections)
            rebuilt_text = " ".join("".join(w["text"] for w in new_words).split())
            updated = {
                **segment,
                "text": rebuilt_text or corrected_text,
                "words": new_words,
            }
            records = [
                {
                    "segment_id": segment["id"],
                    "track": segment["track"],
                    "start_ms": span_start,
                    "end_ms": span_end,
                    "original": c.original,
                    "corrected": c.replacement,
                    "term": c.term,
                    "score": round(c.score, 4),
                }
                for c, (span_start, span_end) in zip(corrections, spans, strict=True)
            ]
            return updated, records

    corrected_text, corrections = corrector.correct(text)
    if not corrections:
        return segment, []
    updated = {**segment, "text": corrected_text}
    seg_start = int(segment["start_ms"])
    seg_end = max(seg_start, int(segment["end_ms"]))
    records = [
        {
            "segment_id": segment["id"],
            "track": segment["track"],
            "start_ms": seg_start,
            "end_ms": seg_end,
            "original": c.original,
            "corrected": c.replacement,
            "term": c.term,
            "score": round(c.score, 4),
        }
        for c in corrections
    ]
    return updated, records


def correct_transcript(
    doc: dict[str, Any],
    glossary: Sequence[str] | None,
    *,
    skip_segment_ids: Collection[int] = (),
    threshold: float = THRESHOLD,
    enabled: bool | None = None,
) -> tuple[dict[str, Any], list[dict[str, Any]]]:
    """Apply glossary term correction to a merged transcript document.

    Returns `(updated_doc, replacements)`. Without a glossary or when disabled
    (`BBB_TERM_CORRECT=off`), `doc` is returned unchanged with an empty list.
    """
    active = is_enabled() if enabled is None else enabled
    cleaned = normalize_glossary(glossary)
    if not active or not cleaned:
        return doc, []

    corrector = Corrector(cleaned, threshold=threshold)
    if not corrector.keys:
        return doc, []

    skip_ids = set(skip_segment_ids)
    new_segments: list[dict[str, Any]] = []
    replacements: list[dict[str, Any]] = []
    changed = False
    for seg in doc.get("segments", []):
        if seg.get("id") in skip_ids:
            new_segments.append(seg)
            continue
        updated_seg, seg_records = correct_segment(seg, corrector)
        if seg_records:
            changed = True
            replacements.extend(seg_records)
        new_segments.append(updated_seg)
    if not changed:
        return doc, []
    return {**doc, "segments": new_segments}, replacements

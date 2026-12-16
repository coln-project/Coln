-- SPDX-FileCopyrightText: 2026 Coln contributors
--
-- SPDX-License-Identifier: Apache-2.0 OR MIT

module Coln.Frontend.Parser.Top where

import Control.Exception (try)
import Control.Monad.IO.Class (MonadIO)
import Control.Monad.State.Strict (modify')
import Data.Foldable (foldlM, forM_)
import Data.Functor.Contravariant (contramap)

import Data.Map.Ordered qualified as OMap
import FNotation (Ntn)
import FNotation qualified as N
import Prettyprinter
import Prettyprinter.Render.Text (renderStrict)

import Coln.Common
import Coln.Core
import Coln.Core.Memoed qualified as M
import Coln.Core.Value qualified as V
import Coln.Diagnostics
import Coln.Elaborator.Debug (runDebug)
import Coln.Elaborator.Environment as Environment
import Coln.Elaborator.Judgment
import Coln.Frontend.Diagnostics
import Coln.Frontend.Notation
import Coln.Frontend.Parser.Expr

theory :: ParserEnv -> Ntn -> Elab (Name, Typ N, Chk D)
theory e n = do
  (pat_n, body_n) <- definition e n
  (name, args) <- unpackArgs e pat_n
  body <- chk e body_n
  let (ty, tm) = withArgs args (Typ $ \_ -> pure $ M.univ TheoryU, body)
  pure $ (name, ty, tm)

elabDefinition :: DiagnosticEnv ElaboratorCode -> Mode -> (Name, Typ N, Chk D) -> Elab (Definition Global)
elabDefinition e m (x, ty, tm) = do
  let tyE = emptyElabEnv e m (BwdNil :> x)
  a <- ty.elab tyE
  let tmE = emptyElabEnvFor e m x a.val
  t <- tm.elab tmE a.val
  let v = V.reflect (V.GlobalVar (V.namedGlobal x v)) V.Id a.val (Just t.val)
  let entry = Definition t a.val v m []
  pure entry

mode :: (MonadIO m) => ParserEnv -> Span -> [Name] -> m Mode
mode _ _ [] = pure Conjunctive
mode _ _ ["ind"] = pure Inductive
mode e sp ms = do
  let msg = "unknown modifiers" <+> hsep (dpretty <$> ms)
  failWith e sp UnknownModifiers msg

attr :: (MonadIO m) => ParserEnv -> Span -> Ntn -> m Attr
attr e sp (N.Juxt (N.Ident (Name [] "expected-error") _) (N.String s _)) = pure $ AttrExpectedError s
attr e sp ntn = do
  let msg = "invalid attr" <+> dpretty ntn
  failWith e sp UnexpectedNotation msg

decl :: DiagnosticEnv ColnCode -> Ntn -> Elab ()
decl e (N.MDecl ms "theory" n sp) = do
  m <- mode (contramap ParserCode e) sp ms
  (x, t, c) <- theory (contramap ParserCode e) n
  ge <- elabDefinition (contramap ElaboratorCode e) m (x, t, c)
  modify' (addDefinition x ge)
decl e (N.MDecl ms "def" n sp) = do
  m <- mode (contramap ParserCode e) sp ms
  (x, t, c) <- def (contramap ParserCode e) n
  ge <- elabDefinition (contramap ElaboratorCode e) m (x, t, c)
  modify' (addDefinition x ge)
decl e (N.MDecl ms "assert_eq" n sp) = do
  let parserEnv = contramap ParserCode e
  m <- mode parserEnv sp ms
  command <- debugCommand parserEnv sp "assert_eq" n
  runDebug (emptyElabEnv (contramap ElaboratorCode e) m BwdNil) command
decl e (N.Block "realm" (Just head) body _) = do
  (x, r) <- realm e head body
  modify' (addRealm x r)
decl e (N.MDecl _ "attr" n sp) = do
  x <- attr (contramap ParserCode e) sp n
  modify' (pushAttr x)
decl e n = unexpectedNotation (contramap ParserCode e) n "top-level declaration"

realmHead :: (MonadIO m) => ParserEnv -> Ntn -> m (Name, Ntn)
realmHead _ (N.Infix (N.Ident x _) (N.Keyword "@" _) n) = pure (x, n)
realmHead e n = unexpectedNotation e n "realm head"

realm :: DiagnosticEnv ColnCode -> Ntn -> [Ntn] -> Elab (Name, Realm)
realm e head def_ns = do
  (x, theory_n) <- realmHead (contramap ParserCode e) head
  theory_typ <- typ (contramap ParserCode e) theory_n
  theory <- theory_typ.elab (emptyElabEnv (contramap ElaboratorCode e) Inductive BwdNil)
  defs <- realmDecls e x theory.val def_ns
  pure (x, Realm theory defs)

elabRealmDefinition :: ElabEnv N -> Mode -> (Typ N, Chk D) -> Elab (Definition Local)
elabRealmDefinition e m (ty, tm) = do
  let e' = e{scope = e.scope{Environment.mode = m}}
  a <- ty.elab e'
  let var = V.LocalVar (FId e'.scope.len)
  let e'' = e'{target = TargetNamed $ V.BareNeutral var V.Id}
  t <- tm.elab e'' a.val
  let v = V.reflect var V.Id a.val (Just t.val)
  pure $ Definition t a.val v m []

realmDecl :: DiagnosticEnv ColnCode -> ElabEnv N -> Ntn -> Elab (Name, Definition Local)
realmDecl de e (N.MDecl ms "def" n sp) = do
  m <- mode (contramap ParserCode de) sp ms
  (x, t, c) <- def (contramap ParserCode de) n
  d <- elabRealmDefinition e{currentPath = e.currentPath :> x} m (t, c)
  pure (x, d)
realmDecl de _ n = unexpectedNotation (contramap ParserCode de) n "realm declaration"

realmDecls :: DiagnosticEnv ColnCode -> Name -> V.Ty N -> [Ntn] -> Elab (OMap Name (Definition Local))
realmDecls de realmName theory ns = do
  let e0 = emptyElabEnv (contramap ElaboratorCode de) Conjunctive (BwdNil :> realmName)
  let e = e0{scope = bind "root" theory Conjunctive e0.scope}
  let addDecl (e', ds) n = do
        (x, d) <- realmDecl de e' n
        pure
          ( e'{scope = let_ x d.reflected d.ty d.mode e'.scope}
          , ds OMap.>| (x, d)
          )
  (_, ds) <- foldlM addDecl (e, OMap.empty) ns
  pure $ ds

tryDecl :: DiagnosticEnv ColnCode -> Globals -> Ntn -> IO Globals
tryDecl e g n@(N.MDecl _ "attr" _ _) = do
  try (execElab (decl e n) g) >>= \case
    Right g' -> pure g'
    Left (_ :: FailException) -> pure g
tryDecl e g n = do
  let expected = case g.attrStack of
        (AttrExpectedError code) : _ -> Just code
        _ -> Nothing

  let reporter = Reporter $ \d -> do
        let actual = renderStrict $ layoutPretty defaultLayoutOptions $ prtCode d.code
        let matched = Just actual == fmap (\code -> "error[" <> code <> "]") expected
        reportTo e.reporter (if matched then fmap ExpectedError d else d)

  result <- try (execElab (decl e{reporter = reporter} n) g)

  case result of
    Right g' -> do
      forM_ expected $ \code ->
        report (contramap ParserCode e) (N.span n) ExpectedErrorNotReached $
          "expected error" <+> pretty code <+> "did not occur"
      pure g'{attrStack = []}
    Left (_ :: FailException) -> pure g{attrStack = []}

top :: DiagnosticEnv ColnCode -> [Ntn] -> IO Globals
top e = foldlM (tryDecl e) emptyGlobals

topFromText :: Reporter ColnCode -> File -> IO Globals
topFromText r f = do
  ts <- N.lex lexConfig (contramap LexerCode r) f
  ns <- N.read readConfig (contramap ReaderCode r) f ts
  top (DiagnosticEnv r f) ns

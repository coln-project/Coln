-- SPDX-FileCopyrightText: 2026 Coln contributors
--
-- SPDX-License-Identifier: Apache-2.0 OR MIT

module Coln.Frontend.Parser.Top where

import Control.Exception (try)
import Control.Monad (when)
import Control.Monad.IO.Class (MonadIO)
import Control.Monad.State.Strict (gets, modify')
import Data.Foldable (foldlM, forM_)
import Data.Functor.Contravariant (contramap)
import Data.List (delete)

import FNotation (Ntn)
import FNotation qualified as N
import Prettyprinter
import Prettyprinter.Render.Text (renderStrict)
import Prelude hiding (lookup)

import Coln.Common
import Coln.Core
import Coln.Core.Memoed qualified as M
import Coln.Core.Syntax qualified as S
import Coln.Diagnostics
import Coln.Elaborator.Debug (runDebug)
import Coln.Elaborator.Judgment
import Coln.Frontend.Diagnostics
import Coln.Frontend.Notation
import Coln.Frontend.Parser.Expr

theory :: ParserEnv -> Ntn -> Elab (Name, Span, Typ N, Chk D)
theory e n = do
  (pat_n, body_n) <- definition e n
  (name, nameSpan, args) <- unpackArgs e pat_n
  body <- chk e body_n
  let (ty, tm) = withArgs args (Typ $ \_ -> pure $ M.univ TheoryU, body)
  pure (name, nameSpan, ty, tm)

elabDefinition :: DiagnosticEnv ElaboratorCode -> Mode -> (Name, Typ N, Chk D) -> Elab Definition
elabDefinition e m (x, ty, tm) = do
  let tyE = emptyElabEnv e m (BwdNil :> x)
  a <- ty.elab tyE
  let tmE = emptyElabEnvFor e m x a.val
  t <- tm.elab tmE a.val
  pure (mkDefinition x a.val t m)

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

checkDuplicate :: ParserEnv -> Name -> Span -> Elab ()
checkDuplicate e x sp = do
  existing <- gets (`lookup` x)
  forM_ existing $ \_ ->
    failWith e sp DuplicateDefinition ("duplicate definition of" <+> dpretty x)

decl :: DiagnosticEnv ColnCode -> Ntn -> Elab ()
decl e (N.MDecl ms "theory" n sp) = do
  let parserEnv = contramap ParserCode e
  m <- mode parserEnv sp (delete "root" ms)
  let isRoot = "root" `elem` ms
  (x, xsp, t, c) <- theory parserEnv n
  checkDuplicate parserEnv x xsp
  ge <- elabDefinition (contramap ElaboratorCode e) m (x, t, c)
  when (isRoot && not (isRecord ge.body.stx)) $
    failWith parserEnv sp UnexpectedNotation "a root theory must be a record signature with no parameters"
  modify' (addDefinition x ge{isRootTheory = isRoot})
 where
  isRecord :: S.El D -> Bool
  isRecord (S.Code TheoryU (S.Record _)) = True
  isRecord _ = False
decl e (N.MDecl ms "def" n sp) = do
  let parserEnv = contramap ParserCode e
  m <- mode parserEnv sp ms
  (x, xsp, t, c) <- def parserEnv n
  checkDuplicate parserEnv x xsp
  ge <- elabDefinition (contramap ElaboratorCode e) m (x, t, c)
  modify' (addDefinition x ge)
decl e (N.MDecl ms "assert_eq" n sp) = do
  let parserEnv = contramap ParserCode e
  m <- mode parserEnv sp ms
  command <- debugCommand parserEnv sp "assert_eq" n
  runDebug (emptyElabEnv (contramap ElaboratorCode e) m BwdNil) command
decl e (N.MDecl _ "attr" n sp) = do
  x <- attr (contramap ParserCode e) sp n
  modify' (pushAttr x)
decl e n = unexpectedNotation (contramap ParserCode e) n "top-level declaration"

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
